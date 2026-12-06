//! Syncing a run's branch onto its base and restacking a task's items: the
//! `sync_base` stage's rebase, the deadline-bound git and forge runner, the
//! restack of an idea's stacked branches, and the workspace methods that
//! start them.

use super::*;

use ::factory::{Blueprint, ForemanJob, Run, RunState, StallCause};
use super::factory_ci::CI_READ_TIMEOUT;
use super::factory_board::{ItemBranch, RestackItem, RestackOnto, RestackStep, restack_plan};
use super::factory_link::GitLink;
use forge::Forge;
use std::collections::BTreeMap;
use std::time::Instant;
use super::factory::{
    base_ref, expect_link, foreman_job_of, lease_free, linked, open_pr_url, restack_link, restack_waits_on, Deadlines,
};

/// The branch `run` works on: an item's `<task branch>-<k>`, else the
/// task's own branch.
pub(crate) fn run_branch(run: &Run, task_branch: &str) -> String {
    match run.item {
        Some(k) => ::factory::item_branch(task_branch, k),
        None => task_branch.to_string(),
    }
}

/// What `sync_base` replays an item's own commits from (its `cut`): for
/// item 2 and up, the run's cut point `cut_from` and the branch below,
/// `onto`. Item 1 (and a run that is not an item) replays everything its
/// base lacks, the idea's spec and plan included (R30): `None`, as for a
/// run with no cut point.
pub(crate) fn sync_cut<'a>(item: Option<u32>, cut_from: Option<&'a str>, onto: &'a str) -> Option<(&'a str, &'a str)> {
    cut_from.filter(|_| item.is_some_and(|k| k > 1)).map(|c| (c, onto))
}

/// The note an item that would start on a worktree with uncommitted
/// changes fails with.
pub(crate) const DIRTY_TREE_NOTE: &str =
    "the worktree has uncommitted changes; commit or discard them and Retry";

/// A git error as a run's failure note: git's own message when it gave one
/// (a refused `branch_from` puts its note there), else the error.
fn git_note(e: &worktrees::GitError) -> String {
    match e {
        worktrees::GitError::Failed { stderr, .. } if !stderr.trim().is_empty() => {
            stderr.trim().to_string()
        }
        other => other.to_string(),
    }
}

/// Put the worktree at `dir` on item branch `branch` before the item's
/// stage starts, and say where the item's own commits start: its cut
/// point (R29), the head of `from` it sits on. Already on it: nothing to
/// do (its own work in progress stays), and the cut point is `from`'s
/// head while the branch holds it, else unknown (`None`, the run keeps
/// its own). Otherwise the tree must be clean ([`DIRTY_TREE_NOTE`]), and
/// the branch is cut from `from` (the branch below), or switched to when
/// it already exists on top of `from`: either way `from`'s head is where
/// it left it. `Err` is the note the item fails with; the worktree is
/// left as it was.
pub(crate) fn prepare_item_branch<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    from: &str,
) -> Result<Option<String>, String> {
    // The factory's own stage files are never the agent's changes.
    if let Err(e) = git.exclude_locally(dir, &[".harness/"]) {
        log::warn!("could not exclude .harness/ in {}: {e}", dir.display());
    }
    let from_head = git.commit_of(dir, &format!("refs/heads/{from}"));
    let current = git.current_branch(dir).map_err(|e| git_note(&e))?;
    if current == branch {
        return Ok(from_head.filter(|h| git.is_ancestor(dir, h, "HEAD").unwrap_or(false)));
    }
    if !git.is_clean(dir).map_err(|e| git_note(&e))? {
        return Err(DIRTY_TREE_NOTE.to_string());
    }
    if !git.ref_exists(dir, &format!("refs/heads/{from}")) {
        return Err(format!(
            "the branch \u{2018}{from}\u{2019} is gone, so \u{2018}{branch}\u{2019} cannot be cut from it"
        ));
    }
    git.branch_from(dir, branch, from).map_err(|e| git_note(&e))?;
    Ok(from_head)
}

/// The note a `sync_base` that hit conflicts fails with.
pub(crate) fn sync_conflict_note(base: &str, files: &[String]) -> String {
    format!(
        "the branch conflicts with {base}: {}; resolve it and Retry",
        files.join(", ")
    )
}

/// The note a `sync_base` fails with when it finds a rebase already in
/// progress in the worktree (one a conflict stage left stopped), which it
/// aborted.
pub(crate) const MID_REBASE_NOTE: &str =
    "the branch was left in the middle of a rebase, so the rebase was aborted; Retry";

/// What a `sync_base` job did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Synced {
    /// The branch already had its base.
    UpToDate,
    /// The branch was replayed onto its base.
    Rebased,
    /// The branch is already on the remote (named), so it was left alone:
    /// rebasing it would rewrite published commits that a plain push could
    /// never replace.
    Published(String),
    /// The replay stopped on conflicts in these files and was left so, the
    /// rebase in progress, for the workflow's conflict stage to resolve.
    Conflict { files: Vec<String> },
}

impl Synced {
    /// The outcome the job ends its stage with, the route it picks: the
    /// conflict route for a conflict left stopped, else the plain one.
    pub(crate) fn outcome(&self) -> Option<&'static str> {
        matches!(self, Synced::Conflict { .. }).then_some(::factory::CONFLICT)
    }

    /// The job's outputs, with `onto` as its `base`. A conflict left
    /// stopped names its files and the git state instead.
    pub(crate) fn outputs(&self, onto: &str) -> BTreeMap<String, serde_json::Value> {
        if let Synced::Conflict { files } = self {
            return BTreeMap::from([
                ("base".to_string(), serde_json::json!(onto)),
                ("files".to_string(), serde_json::json!(files)),
                ("rebase_in_progress".to_string(), serde_json::json!(true)),
            ]);
        }
        let mut outputs = BTreeMap::from([
            ("base".to_string(), serde_json::json!(onto)),
            (
                "rebased".to_string(),
                serde_json::json!(*self == Synced::Rebased),
            ),
        ]);
        if let Synced::Published(remote) = self {
            outputs.insert(
                "note".to_string(),
                serde_json::json!(format!("the branch is already on {remote}; not rebased")),
            );
        }
        outputs
    }
}

/// A `sync_base` job: fetch `remote` through `net` (killed at its
/// deadline, so the job always returns and Restack is never held for
/// good), then rebase the worktree's branch onto `onto` with `git`, and
/// say what it did with the commit of `onto` it now sits on (resolved once,
/// after the fetch; `None` when it was left alone). `published`: the
/// branch left alone when `<remote>/<branch>` exists after the fetch
/// ([`Synced::Published`]): a task branch, or an item's once its run
/// opened a PR ([`sync_published`]); an item's branch before then (`None`)
/// is always rebased. `cut`: for an item above item 1, its run's cut point and
/// the branch below; only the item's own commits are replayed then (R31,
/// [`own_commits_from`]), else (no cut point, or not in the branch's
/// history; item 1) everything `onto` lacks. A conflict is `Err` with
/// [`sync_conflict_note`], the rebase aborted and the worktree clean;
/// with `keep_conflict` (the run's workflow has a conflict route on the
/// stage, [`Blueprint::conflict_route`]) it is left stopped instead, the
/// rebase in progress, and is [`Synced::Conflict`] with no new commit to
/// sit on. A rebase already in progress when it starts (one a conflict
/// stage left) is aborted, and the job fails with [`MID_REBASE_NOTE`]:
/// mid-rebase, HEAD already sits on the base, which would pass for up to
/// date.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_base<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    net: &DeadlineRunner,
    dir: &Path,
    remote: &str,
    onto: &str,
    published: Option<&str>,
    cut: Option<(&str, &str)>,
    keep_conflict: bool,
) -> Result<(Synced, Option<String>), String> {
    if abort_left_rebase(git, dir)? {
        return Err(MID_REBASE_NOTE.to_string());
    }
    // A kill before this one is not the fetch's.
    let _ = net.timed_out();
    if let Err(e) = GitWorktrees::new(net.clone()).fetch(dir, remote) {
        return Err(net.timed_out_note("the fetch").unwrap_or_else(|| git_note(&e)));
    }
    if published.is_some_and(|b| git.ref_exists(dir, &format!("refs/remotes/{remote}/{b}"))) {
        return Ok((Synced::Published(remote.to_string()), None));
    }
    let at = git
        .commit_of(dir, onto)
        .ok_or_else(|| format!("could not find {onto}"))?;
    let branch = git.current_branch(dir).map_err(|e| git_note(&e))?;
    let from = cut.and_then(|(cut_from, below)| own_commits_from(git, dir, &branch, Some(cut_from), Some(below)));
    let outcome = match (&from, keep_conflict) {
        (from, true) => git.rebase_onto_keep_conflict(dir, &at, from.as_deref()),
        (Some(from), false) => git.rebase_onto_from(dir, &at, from),
        (None, false) => git.rebase_onto(dir, &at),
    };
    let synced = match outcome.map_err(|e| git_note(&e))? {
        worktrees::RebaseOutcome::UpToDate => Synced::UpToDate,
        worktrees::RebaseOutcome::Rebased => Synced::Rebased,
        worktrees::RebaseOutcome::Conflict { files } if keep_conflict => {
            return Ok((Synced::Conflict { files }, None));
        }
        worktrees::RebaseOutcome::Conflict { files } => return Err(sync_conflict_note(onto, &files)),
    };
    Ok((synced, Some(at)))
}

/// The branch a `sync_base` job of `run` (whose task's branch is
/// `task_branch`) leaves alone once it is on the remote: a task branch, and
/// an item's own branch once its run recorded an open PR (a verify again,
/// or a held run's Retry, goes through sync_base after the PR is open:
/// rewriting the branch would have its plain push refused). `None`, an
/// item's branch before its PR, always catches up.
pub(crate) fn sync_published(run: &Run, bp: &Blueprint, task_branch: &str) -> Option<String> {
    match run.item {
        None => Some(task_branch.to_string()),
        Some(_) => open_pr_url(run, bp).map(|_| run_branch(run, task_branch)),
    }
}

/// Abort a rebase left in progress in the worktree at `dir`
/// ([`GitWorktrees::abort_rebase`]), so it is clean again; whether there
/// was one.
pub(crate) fn abort_left_rebase<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
) -> Result<bool, String> {
    git.abort_rebase(dir).map_err(|e| git_note(&e))
}

/// [`prepare_item_branch`], unless the worktree is in the middle of a
/// rebase of the item's own branch `branch` (a conflict its catch-up stage
/// left stopped for the conflict stage): then nothing runs that would
/// refuse or disturb it, and the cut point is unknown (`None`, the run
/// keeps its own).
pub(crate) fn prepare_item_unless_rebasing<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    from: &str,
) -> Result<Option<String>, String> {
    let rebasing = git.rebase_head_name(dir).map_err(|e| git_note(&e))?;
    if rebasing.as_deref() == Some(format!("refs/heads/{branch}").as_str()) {
        return Ok(None);
    }
    prepare_item_branch(git, dir, branch, from)
}

/// Whether a `sync_base` job of `run` that ended with `outcome` left a
/// rebase no stage will resolve: it kept a conflict, but its attempt no
/// longer runs (`on_attempts`: the run still has the attempts it had when
/// the job started). A Stop adds no attempt but ends the run; a Stop and
/// Retry adds one, whose own sync_base waits for the abort
/// ([`sync_waits_on_jobs`]).
/// Whether a deliver stage's read, begun when `run` had `attempts`
/// attempts, goes on to push, open or mark a PR: the same attempt still
/// runs. Stop and Mark as done add no attempt but end the run, and then
/// nothing more is pushed.
pub(crate) fn deliver_goes_on(run: &Run, attempts: usize) -> bool {
    run.attempts.len() == attempts && matches!(run.state, RunState::Running { .. })
}

pub(crate) fn kept_conflict_orphaned(run: &Run, outcome: Option<&str>, on_attempts: bool) -> bool {
    outcome == Some(::factory::CONFLICT) && !(on_attempts && matches!(run.state, RunState::Running { .. }))
}

/// Whether `run`, failed (or stopped), may have left a rebase stopped in
/// its worktree, for the app to abort: it failed at a catch-up stage that
/// keeps its conflicts ([`Blueprint::conflict_route`]), or at the stage it
/// hands them to. A run marked done by hand ([`Run::mark_done`]) counts as
/// ending at its current attempt's stage, as a Stop there would.
pub(crate) fn may_leave_a_rebase(bp: &Blueprint, run: &Run) -> bool {
    let stage = match &run.state {
        RunState::Failed { stage, .. } => stage.as_str(),
        RunState::Completed if run.marked_done_at.is_some() => match run.current() {
            Some(a) => a.stage.as_str(),
            None => return false,
        },
        _ => return false,
    };
    bp.conflict_route(stage).is_some() || bp.conflict_source(stage).is_some()
}

/// Whether `run` failed (or was stopped) at a conflict stage of `bp`
/// ([`Blueprint::conflict_source`]): one loaded so may have left its
/// rebase, should the app have quit before aborting it.
pub(crate) fn failed_at_conflict_stage(bp: &Blueprint, run: &Run) -> bool {
    matches!(&run.state, RunState::Failed { stage, .. } if bp.conflict_source(stage).is_some())
}

/// Whether `run`, loaded, may have left a rebase no stage will resolve, to
/// abort once the workspace is built: it failed at a conflict stage
/// ([`failed_at_conflict_stage`]), or openOrchestra quit during a catch-up
/// stage with a conflict route, which may have kept a conflict for a
/// conflict stage that never started (parked as interrupted).
pub(crate) fn rebase_left_on_load(bp: &Blueprint, run: &Run) -> bool {
    let interrupted = match &run.state {
        RunState::NeedsYou { stage, question } => {
            run.is_stalled()
                && bp.conflict_route(stage).is_some()
                && *question == StallCause::Interrupted.question(stage)
        }
        _ => false,
    };
    interrupted || failed_at_conflict_stage(bp, run)
}

/// Whether queued run `run` stays in line while an app job on its task's
/// worktree has not returned (`busy`): a catch-up stage
/// ([`sync_waits_on_jobs`]), and any item, whose launch first puts the
/// worktree on its branch: never while a rebase an earlier item left is
/// being aborted (Mark as done on that item).
pub(crate) fn queued_waits_on_jobs(run: &Run, bp: &Blueprint, busy: bool) -> bool {
    sync_waits_on_jobs(run, bp, busy) || (busy && run.item.is_some())
}

/// Whether `run`'s next launch, its current attempt, is a `sync_base`
/// stage of `bp` that must wait while an app job on its task's worktree
/// has not returned (`busy`): its rebase never races one (an abort, a
/// late job of a stopped attempt).
pub(crate) fn sync_waits_on_jobs(run: &Run, bp: &Blueprint, busy: bool) -> bool {
    busy && run
        .current()
        .is_some_and(|a| foreman_job_of(bp, &a.stage) == Some(ForemanJob::SyncBase))
}

/// Whether an item's cut point may move from `old` to `new` (R31): only
/// forward, onto a commit `old` is under, so a late or stale save never
/// takes the item below's old work for the item's own. An `old` that marks
/// nothing (none, not a commit here, or not in the history of the branch
/// checked out at `dir`, the item's) gives way to any `new`. Restack's own
/// rebase sets the cut point outright instead: the item then sits on
/// `new`, a new history.
pub(crate) fn cut_moves<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    old: Option<&str>,
    new: &str,
) -> bool {
    let Some(old) = old.and_then(|o| git.commit_of(dir, o)) else {
        return true;
    };
    if !git.is_ancestor(dir, &old, "HEAD").unwrap_or(false) {
        return true;
    }
    git.is_ancestor(dir, &old, new).unwrap_or(false)
}

/// The cut point a `sync_base` that `synced` an item onto commit `at` gives
/// the item, whose cut point was `old`: `at`, if the cut point may move
/// there ([`cut_moves`]). After a rebase it always may: `old` is then under
/// `at`, or no longer in the branch's history.
pub(crate) fn synced_cut<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    old: Option<&str>,
    synced: &Synced,
    at: Option<String>,
) -> Option<String> {
    match synced {
        Synced::Rebased | Synced::UpToDate => at.filter(|at| cut_moves(git, dir, old, at)),
        // Not on its base until the rebase finishes.
        Synced::Published(_) | Synced::Conflict { .. } => None,
    }
}

/// Where an item's own commits start in the branch checked out at `dir`
/// (R29, R31): its cut point `cut_from` while that is in the branch's
/// history, moved up to where the branch left `below` (the item below's
/// branch, by its reflog: [`GitWorktrees::fork_point`]) when that is newer,
/// a commit past the cut point and in the branch's history. So it only
/// moves forward: an item moved onto a later commit of the item below (by
/// hand, or by a Restack whose save was lost) does not replay that commit,
/// rewritten since. `None` when there is no cut point or it is not in the
/// branch's history. A git error leaves the cut point as it is.
///
/// `None` too (R33) when that fork point is the item's own: HEAD itself
/// (nothing would be replayed), or a commit `branch`, the item's branch,
/// was once at by its reflog. The branch below held it only by mistake (a
/// fast-forward to the item, undone), and moving from there would drop the
/// item's own commits.
fn own_commits_from<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    cut_from: Option<&str>,
    below: Option<&str>,
) -> Option<String> {
    let cut = git.commit_of(dir, cut_from?)?;
    if !git.is_ancestor(dir, &cut, "HEAD").unwrap_or(false) {
        return None;
    }
    let fork = below
        .and_then(|b| git.fork_point(dir, b, "HEAD").ok().flatten())
        .filter(|f| {
            *f != cut
                && git.is_ancestor(dir, &cut, f).unwrap_or(false)
                && git.is_ancestor(dir, f, "HEAD").unwrap_or(false)
        });
    if let Some(f) = &fork
        && (git.commit_of(dir, "HEAD").as_ref() == Some(f) || git.reflog_has_entry(dir, branch, f).unwrap_or(true))
    {
        return None;
    }
    Some(fork.unwrap_or(cut))
}

/// The note an action on a run gets while a Restack works its task's
/// worktree.
pub(crate) const RESTACKING_NOTE: &str = "Restack is rebasing this task's branches; try again once it is done";

/// How long each of a Restack's network commands (its fetch, a PR read, a
/// PR base edit) may run before it is killed, as long as a CI read is
/// given.
pub(crate) const RESTACK_STEP_TIMEOUT: Duration = CI_READ_TIMEOUT;

/// How long a Restack's push may run before it is killed: longer, as a
/// pre-push hook may run the tests.
pub(crate) const RESTACK_PUSH_TIMEOUT: Duration = Duration::from_secs(300);

/// How a [`DeadlineRunner`] makes the command for a program and its
/// arguments (tests swap in their own).
/// The config a [`DeadlineRunner::hardened`] git runs with: no hooks, no
/// fsmonitor and no askpass, whatever the repository's config says, the
/// same switches the app's own background git queries use.
const GIT_JOB_HARDENING: &[(&str, &str)] = &[
    ("core.hooksPath", "/dev/null"),
    ("core.fsmonitor", "false"),
    ("core.askPass", ""),
];

/// Give `cmd` (a git) [`GIT_JOB_HARDENING`] through `GIT_CONFIG_COUNT`,
/// after any the environment already sets, so every git it starts (a
/// rebase's own) has it too; and an empty `GIT_ASKPASS`, which git reads
/// as no askpass at all, before `core.askPass` or `SSH_ASKPASS`.
fn harden_git(cmd: &mut std::process::Command) {
    // The count the command will see: its own setting (or removal), else
    // what it inherits from this process.
    let own = cmd
        .get_envs()
        .find(|(key, _)| *key == "GIT_CONFIG_COUNT")
        .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
    let count = match own {
        Some(value) => value,
        None => std::env::var("GIT_CONFIG_COUNT").ok(),
    };
    let first: usize = count.and_then(|n| n.parse().ok()).unwrap_or(0);
    for (i, (key, value)) in GIT_JOB_HARDENING.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{}", first + i), key);
        cmd.env(format!("GIT_CONFIG_VALUE_{}", first + i), value);
    }
    cmd.env("GIT_CONFIG_COUNT", (first + GIT_JOB_HARDENING.len()).to_string());
    cmd.env("GIT_ASKPASS", "");
}

/// The git subcommand in `args`, past git's own options (a read-only
/// query's `--no-optional-locks -c core.pager=cat …` first).
fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            // Options whose value is the next argument.
            "-c" | "-C" => {
                args.next();
            }
            a if a.starts_with('-') => {}
            a => return Some(a),
        }
    }
    None
}

type MakeCommand = std::sync::Arc<dyn Fn(&str, &[&str]) -> std::process::Command + Send + Sync>;

/// Runs network commands (git and gh, prompts off) with a deadline:
/// `limit`, or `push_limit` for a `git push`. A command still running then
/// is killed with everything it started, and fails with an error saying so;
/// clones share which deadline was last hit ([`Self::timed_out`]).
/// [`Self::new`] bounds every command (Restack's network runner, which runs
/// nothing local); [`Self::network_only`] bounds only a push, a fetch, an
/// `ls-remote` and `gh`, and leaves local git (a rebase, a checkout and its
/// hooks) unbounded.
///
/// On Unix each command runs in a process group of its own, and the whole
/// group is killed (`SIGKILL` to the group), hooks and remote helpers with
/// it. On Windows the tree is killed with `taskkill /T` and the command
/// with [`std::process::Child::kill`]; a process that left the tree (a
/// detached launcher or hook) may outlive it there.
#[derive(Clone)]
pub(crate) struct DeadlineRunner {
    limit: Duration,
    push_limit: Duration,
    pub(super) killed: std::sync::Arc<std::sync::Mutex<Option<Duration>>>,
    pub(super) make: MakeCommand,
    /// Checked before every command when set ([`Self::linked`]).
    link: Option<std::sync::Arc<GitLink>>,
    /// Only network commands have a deadline; any other runs unbounded.
    pub(super) network_only: bool,
    /// Git runs with no repo-configured program ([`Self::hardened`]).
    hardened: bool,
}

impl DeadlineRunner {
    /// Restack's own: [`RESTACK_STEP_TIMEOUT`], and
    /// [`RESTACK_PUSH_TIMEOUT`] for a push.
    pub(crate) fn new() -> Self {
        let mut runner = Self::with_command(RESTACK_STEP_TIMEOUT, |program, args| {
            let mut cmd = os_compat::process::command(program);
            cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
            cmd
        });
        runner.push_limit = RESTACK_PUSH_TIMEOUT;
        runner
    }

    /// Every command, a push too, given `limit`, made with `make`.
    pub(super) fn with_command(
        limit: Duration,
        make: impl Fn(&str, &[&str]) -> std::process::Command + Send + Sync + 'static,
    ) -> Self {
        DeadlineRunner {
            limit,
            push_limit: limit,
            killed: Default::default(),
            make: std::sync::Arc::new(make),
            link: None,
            network_only: false,
            hardened: false,
        }
    }

    /// The factory jobs' own: a push gets [`RESTACK_PUSH_TIMEOUT`], a
    /// fetch, an `ls-remote` and every `gh` call [`RESTACK_STEP_TIMEOUT`],
    /// and every other command, local git above all, runs unbounded.
    pub(crate) fn network_only() -> Self {
        let mut runner = Self::new();
        runner.network_only = true;
        runner
    }

    /// Archived tasks' Restore's: [`Self::network_only`] (its `ls-remote`
    /// and fetch of a branch only origin has are bounded, its `worktree add`
    /// is not), with no askpass either, so a remote wanting credentials
    /// fails instead of waiting on a prompt nobody sees. The user's own
    /// hooks still run, as for a new task's `worktree add`.
    pub(crate) fn restore() -> Self {
        let mut runner = Self::network_only();
        let make = runner.make.clone();
        runner.make = std::sync::Arc::new(move |program, args| {
            let mut cmd = make(program, args);
            cmd.env("GIT_ASKPASS", "");
            cmd
        });
        runner
    }

    /// This runner, with git's hooks, fsmonitor and askpass off when `on`
    /// ([`GIT_JOB_HARDENING`]), for git and for the git gh runs. For an `unattended` run's jobs: a
    /// repository's own config and hooks can be written by its agent or
    /// arrive with the repo, and nobody watches what they run. Off, git
    /// keeps the user's hooks (pre-push checks, git-lfs).
    pub(crate) fn hardened(mut self, on: bool) -> Self {
        self.hardened = on;
        self
    }

    /// This runner, refusing every command once the worktree's git link
    /// is not `link` ([`GitLink::check`]).
    pub(crate) fn linked(mut self, link: std::sync::Arc<GitLink>) -> Self {
        self.link = Some(link);
        self
    }

    /// The deadline a command was killed at since this was last asked, if
    /// one was; it is asked once per failure, and once before a Restack's
    /// fetch, so an earlier kill (a forge's `gh --version` probe) never
    /// reads as the fetch's.
    pub(super) fn timed_out(&self) -> Option<Duration> {
        self.killed.lock().ok()?.take()
    }

    /// Why a failed `what` (`the push`) failed when a command was killed
    /// at its deadline, else `None`.
    pub(super) fn timed_out_note(&self, what: &str) -> Option<String> {
        self.timed_out()
            .map(|limit| format!("{what} did not finish within {} s", limit.as_secs()))
    }

    /// The deadline of `program` with `args`: a `git push`'s, and a
    /// `gh pr create` or `gh pr edit` that attaches files, is
    /// `push_limit`; with [`Self::network_only`], a command that is not a
    /// network one has none.
    pub(super) fn limit_for(&self, program: &str, args: &[&str]) -> Option<Duration> {
        let git = program == "git";
        let sub = if git { git_subcommand(args) } else { None };
        if sub == Some("push") {
            return Some(self.push_limit);
        }
        // A PR create or edit that uploads attachments may take as long as
        // a push.
        let attaching = program == "gh"
            && args.first() == Some(&"pr")
            && matches!(args.get(1), Some(&"create" | &"edit"))
            && args.contains(&"--attach");
        if attaching {
            return Some(self.push_limit);
        }
        let network = program == "gh" || matches!(sub, Some("fetch" | "ls-remote"));
        (!self.network_only || network).then_some(self.limit)
    }

    /// Run `program` with `args` in `cwd`, killed at its deadline. Its
    /// output is read on threads of its own, so a full pipe never holds it
    /// up; once it exits, its output is waited for a second at most, so a
    /// helper it left behind holding the pipes open never holds Restack.
    fn bounded(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<(Option<i32>, String, String)> {
        use std::io::Read;
        super::factory_link::check_link(self.link.as_deref())?;
        let limit = self.limit_for(program, args);
        let mut cmd = (self.make)(program, args);
        // gh runs git itself (`gh pr create` checks the worktree with `git
        // status`), and its git inherits this environment.
        if self.hardened && matches!(program, "git" | "gh") {
            harden_git(&mut cmd);
        }
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        os_compat::process::own_process_group(&mut cmd);
        let start = Instant::now();
        let mut child = cmd.spawn()?;
        let read = |pipe: Option<Box<dyn Read + Send>>| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut text = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut text);
                }
                let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
            });
            rx
        };
        let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        loop {
            if let Some(status) = child.try_wait()? {
                let until = Instant::now() + Duration::from_secs(1);
                let left = || until.saturating_duration_since(Instant::now());
                let out = stdout.recv_timeout(left()).unwrap_or_default();
                let err = stderr.recv_timeout(left()).unwrap_or_default();
                return Ok((status.code(), out, err));
            }
            if limit.is_some_and(|limit| start.elapsed() >= limit) {
                let limit = limit.unwrap_or_default();
                os_compat::process::kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                if let Ok(mut killed) = self.killed.lock() {
                    *killed = Some(limit);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("`{program}` did not finish within {} s and was stopped", limit.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl worktrees::CommandRunner for DeadlineRunner {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<worktrees::CommandOutput> {
        let (status, stdout, stderr) = self.bounded(cwd, program, args)?;
        Ok(worktrees::CommandOutput { status, stdout, stderr })
    }
}

impl forge::CommandRunner for DeadlineRunner {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<forge::CommandOutput> {
        let (status, stdout, stderr) = self.bounded(cwd, program, args)?;
        Ok(forge::CommandOutput { status, stdout, stderr })
    }
}

/// The cut points a Restack noted (`done`), by run: `ids` are the items'
/// numbers and run ids. Kept whether or not it stopped, as each item's is
/// noted once it sits on its base.
pub(crate) fn restack_cut_updates(ids: &[(u32, String)], done: &Result<Restacked, String>) -> Vec<(String, String)> {
    let Ok(done) = done else {
        return Vec::new();
    };
    done.cut
        .iter()
        .filter_map(|(k, cut)| {
            let id = ids.iter().find(|(i, _)| i == k)?.1.clone();
            Some((id, cut.clone()))
        })
        .collect()
}

/// The end of a Restack of task `task_id` (named `task`), which has
/// returned, so nothing of it can still touch the worktree: it no longer
/// holds the task's runs back, and the note it leaves, with whether it is
/// a failure's.
pub(crate) fn restack_ended(
    restacking: &mut std::collections::HashSet<String>,
    task_id: &str,
    task: &str,
    done: &Result<Restacked, String>,
) -> (String, bool) {
    restacking.remove(task_id);
    restack_note(task, done)
}

/// What a Restack did: the items it rebased, the items it pushed (with
/// `--force-with-lease`), the items whose PR it pointed at a new base,
/// when it stopped early, the item it stopped at with why, and why the
/// worktree could not go back to its branch, should that ever fail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Restacked {
    pub rebased: Vec<u32>,
    pub pushed: Vec<u32>,
    pub retargeted: Vec<u32>,
    /// The PRs it pointed at a new base, in order: each one's URL and
    /// that base.
    pub based: Vec<(String, String)>,
    /// Each item's new cut point (R29): the commit it now sits on, for its
    /// run's `cut_from`, whether or not its push went through.
    pub cut: Vec<(u32, String)>,
    pub stopped: Option<(u32, String)>,
    pub not_back: Option<String>,
}

/// The note Restack stops at item `k` with when its branch has commits on
/// the remote that are not here (R15).
pub(crate) fn remote_only_note(k: u32) -> String {
    format!("item {k}'s branch has commits on the remote that aren't here; bring them in and Restack")
}

/// The note Restack stops at item `k` with when nothing tells its own
/// commits from the old ones of the item below (R29, R31): its run has no
/// cut point, or that point is not in its history; a merge is among the
/// commits it would replay; or, just above a merged item, they start on
/// commits its branch gained after the merge ([`restack_from`]).
pub(crate) fn unclear_base_note(k: u32) -> String {
    format!("item {k}'s base can't be told apart from the item below's old work; rebase it by hand and Restack")
}

/// The note Restack stops at item `k` with when its push failed, with
/// git's `stderr`: the lease refused it (the branch changed on the remote
/// after Restack's fetch), or it failed some other way.
pub(crate) fn push_refused_note(k: u32, stderr: &str) -> String {
    if stderr.contains("stale info") || stderr.contains("[rejected]") {
        format!(
            "item {k}'s branch changed on the remote while Restack ran; it is rebased here but not pushed: {stderr}"
        )
    } else {
        format!("item {k}'s branch is rebased here but could not be pushed: {stderr}")
    }
}

/// Restack the items of the chain on task branch `task_branch` in the
/// worktree at `dir`: `items` are each item's number, the PR its run
/// opened and its cut point. Local git runs through `git`; the fetch and
/// pushes through `net`, and `forge` (which should run on `net` too), each
/// killed at its deadline. Fetches once, first, then reads each PR's state
/// and each branch's tip, brings each branch that is only behind its
/// remote up to it (a fast-forward, R23), then follows [`restack_plan`].
/// Each step switches to the item's branch and, by R15, R17, R29 and R31:
/// - stops when its branch on the remote has commits with no equivalent
///   here past the nearest merged PR below ([`remote_only_note`]);
/// - rebases it onto its base's commit, replaying only its own commits
///   (`git rebase --onto <base> <cut point>`, the cut point moved up to
///   where it left the item below when that is newer, [`restack_from`], so
///   neither a squash-merged PR below nor the item below's old commits are
///   replayed again), or stops when nothing tells them apart
///   ([`unclear_base_note`]); and notes its new cut point (`cut`): that
///   commit, set outright after a rebase, else only moved forward;
/// - pushes it with `--force-with-lease` when it is on the remote and
///   differs from it (a refusal stops it, [`push_refused_note`]);
/// - points its PR at its new base when the PR below merged.
///
/// The first conflict, refusal, failure or command killed at its deadline
/// stops it at that item, nothing above rebased or pushed (a conflict's
/// rebase aborted; a fast-forward made before the plan stays). The
/// worktree goes back to the branch it was on, whatever happened. `Err`
/// before anything was touched: a worktree with changes,
/// not on a branch, with no remote to fetch, a fetch that failed, or a PR
/// whose state could not be read.
pub(crate) fn restack<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    net: &DeadlineRunner,
    forge: &impl Forge,
    dir: &Path,
    task_branch: &str,
    items: &[RestackItem],
) -> Result<Restacked, String> {
    if let Err(e) = git.exclude_locally(dir, &[".harness/"]) {
        log::warn!("could not exclude .harness/ in {}: {e}", dir.display());
    }
    let home = git.current_branch(dir).map_err(|e| git_note(&e))?;
    if home == "HEAD" {
        return Err("the worktree is not on a branch".to_string());
    }
    if !git.is_clean(dir).map_err(|e| git_note(&e))? {
        return Err(DIRTY_TREE_NOTE.to_string());
    }
    let remote = git
        .default_remote(dir)
        .ok_or_else(|| "the repository has no remote to fetch from".to_string())?;
    let default = git.default_branch(dir).map_err(|e| git_note(&e))?;
    let net_git = GitWorktrees::new(net.clone());
    // A kill before this one (say, of the forge's `gh --version` probe) is
    // not the fetch's.
    let _ = net.timed_out();
    // The one fetch: every branch tip and PR state below is read after it.
    if let Err(e) = net_git.fetch(dir, &remote) {
        return Err(net.timed_out_note("the fetch").unwrap_or_else(|| git_note(&e)));
    }
    let mut prs = Vec::with_capacity(items.len());
    // Each PR's base as read: one already on its new base is not pointed
    // there again.
    let mut pr_bases = std::collections::HashMap::new();
    for RestackItem { k, pr_url, cut_from } in items {
        // A PR not found is not merged; one that cannot be read stops it
        // before anything moves, as a merged one taken for open would be
        // rebased and its next left on it.
        let (merged, merged_head) = match pr_url.as_deref().map(|url| forge.pr_head_checks(dir, url)) {
            None | Some(Ok(None)) => (false, None),
            Some(Ok(Some(pr))) => {
                let merged = pr.state == forge::PrState::Merged;
                let head = Some(pr.head.trim().to_string()).filter(|h| merged && !h.is_empty());
                let base = pr.base.trim();
                if !base.is_empty() {
                    pr_bases.insert(*k, base.to_string());
                }
                (merged, head)
            }
            Some(Err(e)) => {
                return Err(net
                    .timed_out_note(&format!("reading the PR of item {k}"))
                    .unwrap_or_else(|| format!("could not read the PR of item {k}: {}", forge_error_text(&e))));
            }
        };
        prs.push((*k, pr_url.clone(), merged, merged_head, cut_from.clone()));
    }
    // Every tip before anything moves: a merged item's is where the item
    // above looks for remote-only commits past (R17).
    let branches: Vec<ItemBranch> = prs
        .into_iter()
        .map(|(k, pr_url, merged, merged_head, cut_from)| {
            let branch = ::factory::item_branch(task_branch, k);
            let tip = git.commit_of(dir, &format!("refs/heads/{branch}"));
            ItemBranch {
                k,
                exists: tip.is_some(),
                branch,
                merged,
                pr_url,
                tip,
                merged_head,
                cut_from,
            }
        })
        .collect();
    // R23: a branch only behind its remote (a commit made on GitHub) is
    // brought up to it, rewriting nothing, so the item above is moved onto
    // the change. A diverged branch is left to R15's stop.
    for item in branches.iter().filter(|i| i.exists) {
        let tracking = format!("refs/remotes/{remote}/{}", item.branch);
        if let Err(e) = git.fast_forward(dir, &item.branch, &tracking) {
            log::warn!("could not bring {} up to {remote}: {}", item.branch, git_note(&e));
        }
    }
    let mut done = Restacked::default();
    for step in restack_plan(&branches) {
        let net = (&net_git, net);
        let pr_base = pr_bases.get(&step.k).map(String::as_str);
        if let Err(note) = restack_step(git, net, forge, dir, (&remote, &default), &step, pr_base, &mut done) {
            done.stopped = Some((step.k, note));
            break;
        }
    }
    if git.current_branch(dir).ok().as_deref() != Some(home.as_str())
        && let Err(e) = git.switch(dir, &home)
    {
        done.not_back = Some(format!(
            "could not switch back to \u{2018}{home}\u{2019}: {}",
            git_note(&e)
        ));
    }
    Ok(done)
}

/// One step of [`restack`], noted in `done` as it goes: `remote` and its
/// `default` branch; `pr_base`, the base the item's PR had when read.
/// `Err` is why it stopped at this item.
#[allow(clippy::too_many_arguments)]
fn restack_step<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    (net_git, net): (&GitWorktrees<DeadlineRunner>, &DeadlineRunner),
    forge: &impl Forge,
    dir: &Path,
    (remote, default): (&str, &str),
    step: &RestackStep,
    pr_base: Option<&str>,
    done: &mut Restacked,
) -> Result<(), String> {
    let k = step.k;
    let (onto, onto_ref, base) = match &step.onto {
        RestackOnto::Branch(b) => (b.clone(), format!("refs/heads/{b}"), b.clone()),
        RestackOnto::Default => (
            format!("{remote}/{default}"),
            format!("refs/remotes/{remote}/{default}"),
            default.to_string(),
        ),
    };
    // The commit it goes onto, by the base's full name (a tag named like it
    // is not it), resolved once: the rebase, and the cut point noted after,
    // are exactly this commit (R31).
    let at = git
        .commit_of(dir, &onto_ref)
        .ok_or_else(|| format!("could not find {onto}"))?;
    let local = format!("refs/heads/{}", step.branch);
    let on_remote = git.commit_of(dir, &format!("refs/remotes/{remote}/{}", step.branch));
    git.switch(dir, &step.branch).map_err(|e| git_note(&e))?;
    // R15: commits that are only on the remote (a review's suggestion, an
    // "Update branch", a push from elsewhere) are never pushed over. The
    // remote's work counts as here when this branch once held it (R20: its
    // reflog shows it, so the rewrite of it was ours), or when every commit
    // of it has an equivalent here, past the nearest merged PR below when
    // the remote branch still holds it (R17: that PR's own commits went in
    // squashed, so none of them has an equivalent here).
    if let (Some(r), Some(p)) = (&on_remote, git.commit_of(dir, &local))
        && !git.is_ancestor(dir, r, &p).map_err(|e| git_note(&e))?
        && !git.reflog_holds(dir, &step.branch, r).map_err(|e| git_note(&e))?
    {
        let limit = step
            .merged_below
            .iter()
            .find(|m| git.commit_of(dir, m).is_some())
            .filter(|m| git.is_ancestor(dir, m, r).unwrap_or(false));
        if !git.cherry(dir, &p, r, limit.map(String::as_str)).map_err(|e| git_note(&e))?.is_empty() {
            return Err(remote_only_note(k));
        }
    }
    // Already on its base: nothing to replay, so no base to find.
    let outcome = if git.is_ancestor(dir, &at, "HEAD").map_err(|e| git_note(&e))? {
        worktrees::RebaseOutcome::UpToDate
    } else {
        match restack_from(git, dir, step, &at)?.as_deref() {
            Some(from) => git.rebase_onto_from(dir, &at, from),
            None => git.rebase_onto(dir, &at),
        }
        .map_err(|e| git_note(&e))?
    };
    // The item now sits on its base: everything past it is its own (R29).
    // Noted before the push, so it is kept even if the push fails. Rebased,
    // it is a new history, and the cut point is set outright; already
    // there, it only moves forward (R31).
    let cut = match outcome {
        worktrees::RebaseOutcome::Conflict { files } => return Err(sync_conflict_note(&onto, &files)),
        worktrees::RebaseOutcome::UpToDate => cut_moves(git, dir, step.cut_from.as_deref(), &at),
        worktrees::RebaseOutcome::Rebased => {
            done.rebased.push(k);
            true
        }
    };
    if cut && step.cut_from.as_ref() != Some(&at) {
        done.cut.push((k, at));
    }
    // Pushed when it is on the remote and differs from it: everything the
    // remote has that is not here has its equivalent here (checked above).
    if let Some(r) = &on_remote
        && git.commit_of(dir, &local).as_ref() != Some(r)
    {
        // Leased on `r`, the tip examined above: the remote-tracking ref may
        // have moved since (every worktree's fetches move it), to commits
        // this step never looked at.
        if let Err(e) = net_git.push_force_with_lease(dir, remote, &step.branch, r) {
            return Err(net
                .timed_out_note("the push")
                .unwrap_or_else(|| push_refused_note(k, &git_note(&e))));
        }
        done.pushed.push(k);
    }
    if let Some(url) = step.retarget.as_ref().filter(|_| pr_base != Some(base.as_str())) {
        if let Err(e) = forge.edit_pr_base(dir, url, &base) {
            return Err(net
                .timed_out_note("the PR base edit")
                .unwrap_or_else(|| forge_error_text(&e)));
        }
        done.retargeted.push(k);
        done.based.push((url.clone(), base));
    }
    Ok(())
}

/// The commit above which `step`'s item has its own commits, the ones a
/// rebase onto `at` (the commit of its base) replays (R29, R31): its run's
/// cut point, or where it left the item below when that is newer
/// ([`own_commits_from`]). Item 1 replays everything the default branch
/// lacks, the idea's spec and plan included (`None`, a plain rebase, R30).
/// `Err` (the note to stop at it with, [`unclear_base_note`]) when nothing
/// tells the item's own work from the old work of the item below:
/// - there is no cut point (a run from before they were kept), or it is
///   not in the item's history;
/// - a merge is among the commits past its cut point (GitHub's "Update
///   branch"): a rebase flattens it, replaying with it the commits of the
///   item below it brought in, which may have been rewritten since;
/// - just above a merged item, those commits start past the head its PR
///   merged at, on commits the default branch lacks: commits its branch
///   gained after the merge, which the rebase would drop.
fn restack_from<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    step: &RestackStep,
    at: &str,
) -> Result<Option<String>, String> {
    if step.k == 1 {
        return Ok(None);
    }
    let unclear = || unclear_base_note(step.k);
    let from = own_commits_from(git, dir, &step.branch, step.cut_from.as_deref(), step.below.as_deref()).ok_or_else(unclear)?;
    // Past the cut point as recorded, which `from` is at or past.
    let cut = step.cut_from.as_deref().unwrap_or(&from);
    if git.has_merge_between(dir, cut, "HEAD").unwrap_or(true) {
        return Err(unclear());
    }
    let late = step
        .merged_head
        .as_deref()
        .and_then(|h| git.commit_of(dir, h))
        .is_some_and(|head| {
            head != from
                && git.is_ancestor(dir, &head, &from).unwrap_or(true)
                && !git.is_ancestor(dir, &from, at).unwrap_or(false)
        });
    if late {
        return Err(unclear());
    }
    Ok(Some(from))
}

/// The note a Restack of task `task` leaves, and whether it is a failure's.
/// Once it went through: `Restack: ` and what it did (`rebased and pushed
/// items 2 and 3; based PR #5 on main`), or `Restack: the stack is
/// already up to date`. Where it stopped: what it did, then the item it
/// stopped at and why, under the task's name.
pub(crate) fn restack_note(task: &str, done: &Result<Restacked, String>) -> (String, bool) {
    let done = match done {
        Ok(done) => done,
        Err(why) => return (format!("‘{task}’: Restack did not start: {why}"), true),
    };
    let parts = restack_done_list(done);
    let mut note = match (&done.stopped, parts.is_empty()) {
        (None, true) => "Restack: the stack is already up to date".to_string(),
        (None, false) => format!("Restack: {}", parts.join("; ")),
        (Some((k, why)), true) => format!("‘{task}’: Restack stopped at item {k}: {why}"),
        (Some((k, why)), false) => format!(
            "‘{task}’: Restack {}, then stopped at item {k}: {why}",
            parts.join("; ")
        ),
    };
    if let Some(why) = &done.not_back {
        note.push_str(&format!("; {why}"));
    }
    (note, done.stopped.is_some() || done.not_back.is_some())
}

/// What a Restack did, part by part: `rebased and pushed items 2 and 3`,
/// `rebased item 1`, `pushed item 4` (a push of a branch rebased earlier,
/// whose push failed then), `based PR #5 on main`.
fn restack_done_list(done: &Restacked) -> Vec<String> {
    let items = |ks: &[u32]| {
        let s = if ks.len() == 1 { "" } else { "s" };
        let ks: Vec<String> = ks.iter().map(u32::to_string).collect();
        format!("item{s} {}", and_list(&ks))
    };
    let pushed = |k: &u32| done.pushed.contains(k);
    let both: Vec<u32> = done.rebased.iter().copied().filter(pushed).collect();
    let rebased_only: Vec<u32> = done.rebased.iter().copied().filter(|k| !pushed(k)).collect();
    let pushed_only: Vec<u32> = done
        .pushed
        .iter()
        .copied()
        .filter(|k| !done.rebased.contains(k))
        .collect();
    let mut parts = Vec::new();
    if !both.is_empty() {
        parts.push(format!("rebased and pushed {}", items(&both)));
    }
    if !rebased_only.is_empty() {
        parts.push(format!("rebased {}", items(&rebased_only)));
    }
    if !pushed_only.is_empty() {
        parts.push(format!("pushed {}", items(&pushed_only)));
    }
    // The PRs pointed at a new base, by base, in order: `PR #5`, `PRs #5
    // and #7`, or by item for a URL with no number.
    let mut bases: Vec<&str> = Vec::new();
    for (_, base) in &done.based {
        if !bases.contains(&base.as_str()) {
            bases.push(base);
        }
    }
    for base in bases {
        let prs: Vec<(Option<u64>, u32)> = done
            .based
            .iter()
            .zip(&done.retargeted)
            .filter(|((_, b), _)| b == base)
            .map(|((url, _), k)| (super::factory_board::pr_number(url), *k))
            .collect();
        let named = if prs.iter().all(|(n, _)| n.is_some()) {
            let s = if prs.len() == 1 { "" } else { "s" };
            let ns: Vec<String> = prs.iter().filter_map(|(n, _)| n.map(|n| format!("#{n}"))).collect();
            format!("PR{s} {}", and_list(&ns))
        } else {
            let s = if prs.len() == 1 { "" } else { "s" };
            let ks: Vec<u32> = prs.iter().map(|(_, k)| *k).collect();
            format!("the PR{s} of {}", items(&ks))
        };
        parts.push(format!("based {named} on {base}"));
    }
    parts
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The ref a run that is not an item (and item 1) catches up with:
/// `<remote>/<default branch>`, with the remote. `None` without a remote.
pub(crate) fn default_base<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
) -> Option<(String, String)> {
    let remote = git.default_remote(dir)?;
    let default = git.default_branch(dir).ok()?;
    let base = format!("{remote}/{default}");
    Some((remote, base))
}

/// A forge error as the run bar and its note show it.
pub(crate) fn forge_error_text(e: &forge::ForgeError) -> String {
    match e {
        forge::ForgeError::Unavailable => {
            "the GitHub CLI (gh) is not installed or not signed in".to_string()
        }
        other => other.to_string(),
    }
}

impl Deadlines for DeadlineRunner {
    fn clear(&self) {
        let _ = self.timed_out();
    }

    fn note(&self, what: &str) -> Option<String> {
        self.timed_out_note(what)
    }
}

impl HarnessWorkspace {
    /// A `sync_base` stage: fetch, then rebase the run's branch onto its
    /// base ([`base_ref`]: the item below's branch, else
    /// `<remote>/<default>`), off the UI thread. A conflict, when the run's
    /// workflow routes one on ([`Blueprint::conflict_route`]), is left
    /// stopped and ends the stage on that route; otherwise it fails the run
    /// with the files, the rebase aborted.
    pub(super) fn run_factory_sync_base(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task_branch) = self.factory_member(run_id).map(|m| m.branch.clone()) else {
            return self.fail_factory_run(run_id, "the task's worktree is gone", window, cx);
        };
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        // The run's own copy of the workflow decides, not the built-in.
        let keep_conflict = matches!(
            &live.run.state,
            RunState::Running { stage } if live.blueprint.conflict_route(stage).is_some()
        );
        let cwd = live.cwd.clone();
        let item = live.run.item;
        // A task branch already pushed is not rewritten, nor an item's
        // whose PR is open; an item's own branch otherwise catches up, an
        // item above item 1 replaying only its own commits.
        let published = sync_published(&live.run, &live.blueprint, &task_branch);
        let attempts = live.run.attempts.len();
        let task_id = live.run.task_id.clone();
        // The cut point as the job starts: the one it replays from, and the
        // one it may replace (R31).
        let old_cut = live.run.cut_from.clone();
        let read_cut = old_cut.clone();
        self.factory.worktree_jobs.begin(&task_id);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    link.guard(|| {
                        let git = GitWorktrees::new(linked(&link, hardened));
                        let (remote, default_ref) = default_base(&git, &cwd)
                            .ok_or_else(|| "the repository has no remote to fetch from".to_string())?;
                        let onto = base_ref(item, &task_branch, &default_ref);
                        let cut = sync_cut(item, old_cut.as_deref(), &onto);
                        let net = DeadlineRunner::new().hardened(hardened).linked(link.clone());
                        let (synced, at) = sync_base(
                            &git,
                            &net,
                            &cwd,
                            &remote,
                            &onto,
                            published.as_deref(),
                            cut,
                            keep_conflict,
                        )?;
                        // An item now sits on its base: its new cut point (R29).
                        let cut = item.and_then(|_| synced_cut(&git, &cwd, old_cut.as_deref(), &synced, at));
                        Ok((synced.outputs(&onto), synced.outcome(), cut))
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Returned, whatever became of the run: Restack may run.
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
                // The branch moved whatever became of the stage: its cut
                // point is kept (R29, R31).
                if let Ok((_, _, Some(cut))) = &result {
                    ws.factory_keep_cut(&run_id, read_cut.as_deref(), cut, cx);
                }
                let outcome = result.as_ref().ok().and_then(|(_, outcome, _)| *outcome);
                // Stopped while the job ran (its Stop skipped the cleanup,
                // the job being busy): the conflict it left stopped is no
                // stage's to resolve.
                let on_attempts = ws.factory_on_attempts(&run_id, attempts);
                if ws
                    .factory
                    .runs
                    .get(&run_id)
                    .is_some_and(|l| kept_conflict_orphaned(&l.run, outcome, on_attempts))
                {
                    ws.factory_abort_rebase(&run_id, cx);
                } else if on_attempts {
                    let result = result.map(|(outputs, _, _)| outputs);
                    ws.finish_factory_job(&run_id, outcome, result, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether a Restack is rebasing task `task_id`'s worktree.
    pub(crate) fn factory_restacking(&self, task_id: &str) -> bool {
        self.factory.restacking.contains(task_id)
    }

    /// Why Restack cannot run on task `task_id` (slug `task_slug`) now
    /// ([`factory_board::restack_blocked`]): a run of it is running, here
    /// or on the board; an app job on its worktree has not returned; or a
    /// stalled or limited run's agent still has its tab open, and may
    /// start again at any moment ([`restack_waits_on`]). The Restack button
    /// and [`Self::factory_restack`] both ask this.
    pub(crate) fn factory_restack_blocked(&self, task_id: &str, task_slug: &str) -> Option<&'static str> {
        let runs = || self.factory.runs.values().filter(|l| l.run.task_id == task_id);
        if runs().any(|l| matches!(l.run.state, RunState::Running { .. })) {
            return Some(factory_board::RESTACK_BUSY_TIP);
        }
        // That run's Retry comes first: the owner was told to check the
        // config, and Restack would run git in it.
        if runs().any(|l| l.run.stopped_for_git_config()) {
            return Some(factory_board::RESTACK_CONFIG_TIP);
        }
        let waiting_open = runs().any(|l| {
            let tab = l.run.current().and_then(|a| a.tab_id);
            restack_waits_on(&l.run, tab.is_some_and(|tab| self.factory_tab_open(&l.member_key, tab)))
        });
        let busy = self.factory.worktree_jobs.busy(task_id) || waiting_open;
        factory_board::restack_blocked(&self.factory_board, task_slug, busy)
    }

    /// **Restack** on an idea of task `task_id`: rebase its items (`items`:
    /// each one's number and the PR its run opened) onto the ones below,
    /// in its worktree, off the UI thread ([`restack`]), and say what
    /// happened. Refused while a run of the task is running or a Restack
    /// already is; meanwhile none of the task's runs launches (each waits
    /// in line), and they start once it is done.
    pub(crate) fn factory_restack(
        &mut self,
        task_id: &str,
        items: Vec<(u32, Option<String>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        let Some(member) = task.members.first().filter(|_| task.members.len() == 1) else {
            return;
        };
        // Checked again here, not only when the button was drawn.
        let blocked = self.factory_restack_blocked(&task.id, &task.slug);
        if let Some(why) = blocked.or_else(|| {
            (!self.factory.restacking.insert(task.id.clone())).then_some(factory_board::RESTACK_BUSY_TIP)
        }) {
            self.set_error_note(format!("‘{}’: {why}", task.name));
            cx.notify();
            return;
        }
        cx.notify();
        let (dir, branch, task_id, name, slug) = (
            member.path.clone(),
            member.branch.clone(),
            task.id.clone(),
            task.name.clone(),
            task.slug.clone(),
        );
        let repo_root = self
            .data
            .repos
            .iter()
            .find(|r| r.name == member.repo)
            .map(|r| r.repo_root.clone());
        // What the task's runs recorded of the worktree's own git config
        // (the live run's, else the board's), and whether its workflow is
        // unattended: Restack's git runs under both.
        let (records, hardened) = self.factory_restack_guard(&task.id, &items);
        // Each item's run, and its cut point as of now: the live run's,
        // else the board's.
        let ids: Vec<(u32, String)> = items.iter().map(|(k, _, id)| (*k, id.clone())).collect();
        let items: Vec<RestackItem> = items
            .into_iter()
            .map(|(k, pr_url, id)| {
                let cut_from = match self.factory.runs.get(&id) {
                    Some(live) => live.run.cut_from.clone(),
                    None => self
                        .factory_board
                        .iter()
                        .find(|e| e.run.id == id)
                        .and_then(|e| e.run.cut_from.clone()),
                };
                RestackItem { k, pr_url, cut_from }
            })
            .collect();
        cx.spawn_in(window, async move |view, cx| {
            // Each network command is killed at its deadline, so this
            // returns, and only then are the task's runs let go: nothing of
            // it can touch the worktree after.
            let done = cx
                .background_spawn(async move {
                    let link = restack_link(repo_root.as_deref(), &dir, &records)?;
                    link.guard(|| {
                        let git = GitWorktrees::new(linked(&link, hardened));
                        let net = DeadlineRunner::new().hardened(hardened).linked(link.clone());
                        let forge = GhCli::with_runner(net.clone());
                        restack(&git, &net, &forge, &dir, &branch, &items)
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                let (note, failed) = restack_ended(&mut ws.factory.restacking, &task_id, &name, &done);
                ws.set_note_as(note, failed);
                for (id, cut) in restack_cut_updates(&ids, &done) {
                    ws.factory_set_cut_from(&slug, &id, cut, cx);
                }
                ws.reload_factory_board(cx);
                ws.factory_drain_queue(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// For a Restack of task `task_id`'s `items` (their run ids last): the
    /// records of the worktree's own git config its runs keep (each run's
    /// as loaded here, else as the board read it; the idea's and the
    /// items'), and whether any of them follows an `unattended` workflow.
    fn factory_restack_guard(&self, task_id: &str, items: &[(u32, Option<String>, String)]) -> (Vec<String>, bool) {
        let ids: Vec<&str> = items.iter().map(|(_, _, id)| id.as_str()).collect();
        let parents: Vec<String> = ids
            .iter()
            .filter_map(|id| match self.factory.runs.get(*id) {
                Some(live) => live.run.parent.clone(),
                None => self.factory_board.iter().find(|e| e.run.id == *id).and_then(|e| e.run.parent.clone()),
            })
            .collect();
        let wanted = |id: &str| ids.contains(&id) || parents.iter().any(|p| p == id);
        let mut records: Vec<String> = Vec::new();
        let mut hardened = false;
        let mut seen: Vec<&str> = Vec::new();
        for live in self.factory.runs.values().filter(|l| l.run.task_id == task_id && wanted(&l.run.id)) {
            seen.push(&live.run.id);
            records.extend(live.run.git_config.clone());
            hardened |= live.blueprint.permissions == ::factory::Permissions::Unattended;
        }
        for e in self.factory_board.iter().filter(|e| e.task_id == task_id && wanted(&e.run.id)) {
            if seen.contains(&e.run.id.as_str()) {
                continue;
            }
            records.extend(e.run.git_config.clone());
            if let factory_board::EntryWorkflow::Own(bp) = &e.workflow {
                hardened |= bp.permissions == ::factory::Permissions::Unattended;
            }
        }
        records.sort();
        records.dedup();
        (records, hardened)
    }

    /// Keep `cut` as loaded item run `run_id`'s cut point, saved, while
    /// this instance drives it, and while its cut point is still `was`, the
    /// one the job that found `cut` read (and checked `cut` against, R31):
    /// a cut point set since is newer.
    pub(super) fn factory_keep_cut(&mut self, run_id: &str, was: Option<&str>, cut: &str, cx: &mut App) {
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        if live.run.item.is_none()
            || live.run.cut_from.as_deref() == Some(cut)
            || live.run.cut_from.as_deref() != was
        {
            return;
        }
        live.run.cut_from = Some(cut.to_string());
        self.save_factory_run(run_id, cx);
    }

    /// Set item run `run_id`'s (of task `slug`) cut point to `cut` and save
    /// it: the loaded run while this instance drives it, else its file
    /// (a built idea's items are not loaded), unless another instance
    /// holds it.
    fn factory_set_cut_from(&mut self, slug: &str, run_id: &str, cut: String, cx: &mut App) {
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if !live.held() {
                log::warn!("factory run {run_id} is driven elsewhere; its cut point is not kept");
                return;
            }
            if live.run.cut_from.as_deref() != Some(cut.as_str()) {
                live.run.cut_from = Some(cut);
                self.save_factory_run(run_id, cx);
            }
            return;
        }
        let dir = ::factory::runs_dir(&self.data_dir.join("tasks"), slug);
        if !lease_free(&dir, run_id) {
            log::warn!("factory run {run_id} is driven elsewhere; its cut point is not kept");
            return;
        }
        let Some(mut run) = ::factory::load_runs(&dir).into_iter().find(|r| r.id == run_id) else {
            return;
        };
        run.cut_from = Some(cut);
        if let Err(e) = ::factory::save_run(&dir, &run) {
            log::warn!("could not save factory run {run_id}: {e}");
        }
    }
}
