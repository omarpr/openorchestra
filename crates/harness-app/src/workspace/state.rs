//! Split out of `workspace.rs` (see its module docs). Pure relocation:
//! `impl HarnessWorkspace` methods for this feature area.

use super::*;

mod alerts;
mod git_status;
mod hosted;
mod pr_news;
mod review;
mod tabs;
pub(crate) use alerts::*;

/// The ref the diff panel measures from, for a given base and repo.
///
/// `Uncommitted` maps to `HEAD`, which collapses `GitWorktrees::diff`'s
/// `merge-base HEAD HEAD` to `HEAD` and leaves `git diff HEAD` — the working
/// tree. That is not a new code path: it is the one the main entry has always
/// taken, which is why main showed uncommitted work while tasks showed the
/// whole branch. The toggle makes the choice deliberate instead of a side
/// effect of which row you clicked.
pub(crate) fn diff_base_ref(base: DiffBase, compare_ref: &str) -> &str {
    match base {
        DiffBase::Uncommitted => "HEAD",
        DiffBase::DefaultBranch => compare_ref,
    }
}

/// The main checkout's selection.
///
/// `compare_ref` is the repo's default branch, like a worktree's. It used to
/// be a hardcoded `"HEAD"` from before the diff-base menu existed (main only
/// ever showed uncommitted work); with the menu, that made "vs <branch>" read
/// "vs HEAD" and diff exactly what "Uncommitted" does. Uncommitted still maps
/// to `HEAD` through [`diff_base_ref`].
fn main_resolved(r: &crate::data::RepoView) -> Resolved {
    Resolved {
        key: format!("main:{}", r.name),
        path: r.repo_root.clone(),
        editor_path: r.repo_root.clone(),
        agent_kind: None,
        compare_ref: r.compare_ref.clone(),
        branch: r.head_branch.clone(),
        task_id: None,
    }
}

impl HarnessWorkspace {
    /// What the current selection points at: its pane key, cwd and agent.
    pub(crate) fn resolve(&self) -> Option<Resolved> {
        self.resolve_selection(&self.selection)
    }

    /// What `sel` would point at if it were selected. Lets a caller target a
    /// pane the user is not looking at (a factory stage in another task)
    /// without moving the selection.
    pub(crate) fn resolve_selection(&self, sel: &Selection) -> Option<Resolved> {
        let primary = self.data.repos.first()?;
        let main_of = main_resolved;
        match sel {
            Selection::Main(repo) => {
                let r = self
                    .data
                    .repos
                    .iter()
                    .find(|x| &x.name == repo)
                    .unwrap_or(primary);
                Some(main_of(r))
            }
            Selection::Worktree(id) => {
                // Prefer task selection when the worktree belongs to a task.
                if let Some(entry) = self.manager.registry.get(id)
                    && let Some(tid) = &entry.task_id
                {
                    return self.resolve_task(tid, Some(id));
                }
                for r in &self.data.repos {
                    if let Some(w) = r.worktrees.iter().find(|w| &w.id == id) {
                        return Some(Resolved {
                            key: id.clone(),
                            path: w.path.clone(),
                            editor_path: w.path.clone(),
                            agent_kind: Some(
                                self.manager
                                    .registry
                                    .get(id)
                                    .map(|e| e.agent_kind.clone())
                                    .unwrap_or_default(),
                            ),
                            compare_ref: r.compare_ref.clone(),
                            branch: w.branch.clone(),
                            task_id: None,
                        });
                    }
                }
                Some(main_of(primary))
            }
            Selection::Task { task_id, member_id } => {
                self.resolve_task(task_id, member_id.as_deref())
            }
        }
    }

    /// Switch what the diff panel measures against, and recompute.
    ///
    /// App-wide and persisted: one setting to reason about, and it survives a
    /// restart. `recompute_diff` bumps `diff_gen`, so a computation still in
    /// flight for the base just left is discarded rather than landing late.
    pub(crate) fn set_diff_base(&mut self, base: DiffBase, cx: &mut Context<Self>) {
        self.diff_base_menu = None;
        if self.prefs.diff_base == base {
            cx.notify();
            return;
        }
        self.prefs.diff_base = base;
        self.save_prefs(cx);
        self.recompute_diff(cx);
        cx.notify();
    }

    fn resolve_task(&self, task_id: &str, member_id: Option<&str>) -> Option<Resolved> {
        use super::coordinator::{TaskFocus, task_focus};
        let task = self.task_store.get(task_id)?;
        let home = task.home_member()?;
        let compare_ref_of = |repo: &str| {
            self.data
                .repos
                .iter()
                .find(|r| r.name == repo)
                .map(|r| r.compare_ref.clone())
                .unwrap_or_else(|| "HEAD".into())
        };
        // A member id that no longer names a member (stale selection) falls
        // back to the task itself rather than blanking the pane.
        let focus = task_focus(task, member_id).or_else(|| task_focus(task, None))?;
        let focused = match focus {
            TaskFocus::Member(m) => m,
            // The coordinator has no repo: its cwd is the task folder. Editor
            // and diff baseline borrow the home member's so the editor and
            // DIFF still have a project to show.
            TaskFocus::Coordinator => {
                let tasks_root = self.data_dir.join("tasks");
                return Some(Resolved {
                    key: a2a_broker::coordinator_pane_key(task_id),
                    path: worktrees::task_coordinator_dir(&tasks_root, &task.slug),
                    editor_path: home.path.clone(),
                    agent_kind: Some(task.agent_kind.clone()),
                    compare_ref: compare_ref_of(&home.repo),
                    branch: home.branch.clone(),
                    task_id: Some(task_id.to_string()),
                });
            }
        };
        let compare_ref = compare_ref_of(&focused.repo);
        // Per-member context: agent/shell cwd and pane key follow the focused
        // member. Unified DIFF stays task-scoped.
        Some(Resolved {
            key: a2a_broker::task_member_pane_key(task_id, &focused.worktree_id),
            path: focused.path.clone(),
            editor_path: focused.path.clone(),
            agent_kind: Some(task.agent_kind.clone()),
            compare_ref,
            branch: focused.branch.clone(),
            task_id: Some(task_id.to_string()),
        })
    }

    /// `HARNESS_*` for a resolved target, as `new-session -e` pairs.
    ///
    /// This is the same context hook scripts get, handed to the tmux session so
    /// the pane's shell inherits it instead of having `export` lines typed into
    /// it after setup runs. A project's plain worktree gets what its setup
    /// scripts get ([`plain_pane_env`]); a bare `main` checkout nothing. An
    /// agent tab's `oo` identity is not in here: it is minted per agent tab
    /// ([`Self::oo_launch_env`]).
    pub(crate) fn pane_env(&self, r: &Resolved) -> Vec<(String, String)> {
        let Some(task_id) = &r.task_id else {
            return self
                .plain_worktree(&r.key)
                .map(plain_pane_env)
                .unwrap_or_default();
        };
        let Some(task) = self.task_store.get(task_id) else {
            return Vec::new();
        };
        let tasks_root = self.data_dir.join("tasks");
        if r.key == a2a_broker::coordinator_pane_key(task_id) {
            // The coordinator owns no repo, so no HARNESS_WORKTREE /
            // REPO_ROOT / BRANCH: handing it the home member's would make
            // hooks and the agent treat the home repo as its own again.
            let mut pairs = vec![
                ("HARNESS_TASK_ID".to_string(), task_id.clone()),
                ("HARNESS_TASK_SLUG".to_string(), task.slug.clone()),
            ];
            if let Some(home) = task.home_path() {
                pairs.push((
                    "HARNESS_HOME_WORKTREE".into(),
                    home.to_string_lossy().into_owned(),
                ));
            }
            if let Ok(Some(path)) = worktrees::ensure_task_agent_context(task, &tasks_root) {
                pairs.push((
                    agent_runtime::HARNESS_TASK_CONTEXT.to_string(),
                    path.to_string_lossy().into_owned(),
                ));
            }
            return pairs;
        }
        let member = match task
            .members
            .iter()
            .find(|m| m.path == r.path)
            .or_else(|| task.home_member())
        {
            Some(m) => m,
            None => return Vec::new(),
        };
        let Some(entry) = self.manager.registry.get(&member.worktree_id) else {
            return Vec::new();
        };
        let env = worktrees::HookEnv {
            repo_root: entry.repo_root.clone(),
            worktree: member.path.clone(),
            branch: member.branch.clone(),
            task_slug: task.slug.clone(),
            task_id: Some(task_id.clone()),
            home_worktree: task.home_path().map(|p| p.to_path_buf()),
        };
        let mut pairs: Vec<(String, String)> = env.to_map().into_iter().collect();
        if let Ok(Some(path)) = worktrees::ensure_task_agent_context(task, &tasks_root) {
            pairs.push((
                agent_runtime::HARNESS_TASK_CONTEXT.to_string(),
                path.to_string_lossy().into_owned(),
            ));
        }
        pairs
    }

    pub(crate) fn ensure_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.resolve() else { return };
        if self.make_pane_live(&r, window, cx) {
            self.evict_stale_panes(&r.key, cx);
        }
    }

    /// Build `r.key`'s pane set if it is not live: its saved tabs restored,
    /// or its first tab opened. Returns whether it built one.
    ///
    /// The restore path reads the selection (`open_tab`, `restore_tabs`), so
    /// `r` must be what [`Self::resolve`] returns while this runs. Eviction
    /// is the caller's: it decides which pane is the one on screen.
    fn make_pane_live(
        &mut self,
        r: &Resolved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Every path that can spawn a task pane (select, startup restore,
        // notification click) goes through here, so the task's broker is up
        // before its agents are. Idempotent, and a no-op for single-member
        // tasks.
        if let Some(tid) = &r.task_id {
            self.ensure_task_broker(tid);
        }
        self.pane_clock = self.pane_clock.wrapping_add(1);
        if let Some(existing) = self.panes.get_mut(&r.key) {
            existing.last_used = self.pane_clock;
            // A set built some other way (file tabs only, say) gets its
            // Factory tab too.
            if let Some(tid) = &r.task_id {
                self.ensure_factory_tab(tid, cx);
            }
            return false;
        }

        // The coordinator's cwd is the task folder, which nothing else
        // creates: make it before a shell, agent, or status watch lands there.
        let is_coordinator = r
            .task_id
            .as_ref()
            .is_some_and(|tid| r.key == a2a_broker::coordinator_pane_key(tid));
        if is_coordinator && let Err(e) = std::fs::create_dir_all(&r.path) {
            log::warn!("could not create coordinator dir {}: {e}", r.path.display());
        }

        // Read before the restore: whether the set was saved on a tab.
        let saved_active = self
            .panes_state
            .worktrees
            .get(&r.key)
            .and_then(|w| w.active);
        let restored = self.restore_tabs(&r.key, window, cx);
        if !restored {
            // A multi-project task opens on its coordinator agent, so
            // clicking the task lands somewhere you can talk to. Repo
            // members are specialists and open on a shell.
            match r.agent_kind.clone().filter(|_| is_coordinator) {
                Some(kind) => self.open_tab(TabKind::Agent(kind), window, cx),
                None => self.open_tab(TabKind::Shell, window, cx),
            }
        }
        // A task with a factory run shows it first, in its Factory tab
        // (never saved, so it is added here each time). The restored active
        // tab stays; a set opened afresh, or saved while on the Factory tab
        // (saved with no active tab), shows the Factory tab.
        if let Some(tid) = &r.task_id {
            self.ensure_factory_tab(tid, cx);
            if tabs::factory_tab_first_shown(restored, saved_active) {
                // `open_tab` focused the shell it opened, now hidden.
                self.show_factory_tab(&r.key, window, cx);
                // The restore saved the tab it chose; save this choice instead.
                self.save_panes(cx);
            }
        }
        true
    }

    /// The brief a `kind` agent launching in pane `r` starts on, with its
    /// task's id, and no longer pending; `None` when the task has no pending
    /// brief or `r` is not its main agent ([`brief_goes_to`]).
    ///
    /// The main agent's first launch settles the brief either way, so a
    /// later agent there never starts on it a second time. One that cannot
    /// take a first prompt (OpenCode, a command override) is handed the
    /// task context its own way ([`agent_runtime::apply_task_context`]).
    pub(crate) fn take_pending_brief(
        &mut self,
        r: &Resolved,
        kind: &AgentKind,
    ) -> Option<(String, String)> {
        let tid = r.task_id.as_ref()?;
        if !self.brief_pending.contains(tid) {
            return None;
        }
        let task = self.task_store.get(tid)?;
        if !brief_goes_to(task, &r.key) {
            return None;
        }
        let tasks_root = self.data_dir.join("tasks");
        let brief = worktrees::read_task_brief(&tasks_root, &task.slug);
        let path = worktrees::task_brief_path(&tasks_root, &task.slug);
        self.brief_pending.remove(tid);
        if !takes_first_prompt(kind) || self.has_command_override(kind) {
            return None;
        }
        Some((tid.clone(), brief_turn(&brief?, &path)))
    }

    /// The user replaced `kind`'s launch command with a line of their own
    /// (Settings → Agents). Such a launch cannot take a first message.
    pub(crate) fn has_command_override(&self, kind: &AgentKind) -> bool {
        self.prefs
            .agents
            .get(kind.as_str())
            .is_some_and(|p| p.command.is_some())
    }

    /// Fidelity for notifications: prefs signal profile for custom agents,
    /// else the kind's built-in declaration.
    pub(crate) fn fidelity_for_kind(&self, kind: &AgentKind) -> WaitFidelity {
        if let Some(signal) = self
            .prefs
            .agents
            .get(kind.as_str())
            .and_then(|p| p.signal.as_ref())
        {
            return signal.fidelity;
        }
        agent_runtime::fidelity_for(kind)
    }

    /// Prepare the worktree's agent adapter synchronously (in-memory wiring
    /// only) and return the filesystem-dependent command preparation to run
    /// on a background worker.
    ///
    /// Wires the tab's status signal and prepares the worktree's git excludes.
    ///
    /// A user command override replaces the launch command but NOT the
    /// adapter wiring: hooks, excludes, and the status watch still belong to
    /// the kind, or an overridden Claude Code would silently lose its status
    /// pill and notifications.
    pub(crate) fn prepare_agent_launch(
        &mut self,
        kind: &AgentKind,
        r: &Resolved,
        tab_id: u64,
    ) -> AgentLaunchPrep {
        let agent_pref = self.prefs.agents.get(kind.as_str());
        let signal = agent_pref.and_then(|p| p.signal.clone());
        let override_cmd = agent_pref.and_then(|p| p.command.clone());
        let runtime =
            agent_runtime::runtime_for_with_signal(kind, &r.path, &self.state_dir, signal);
        // Worktrees and main checkouts are watched up front with their own
        // kinds; only the coordinator's task folder (created on first open)
        // is watched here, so opening an agent in a worktree never retags
        // that root's fallback kind. Already watched is a harmless error.
        let is_coordinator = r
            .task_id
            .as_ref()
            .is_some_and(|tid| r.key == a2a_broker::coordinator_pane_key(tid));
        if is_coordinator && let Some(source) = &mut self.status_source {
            let _ = source.watch(&r.path, kind.clone());
        }
        // Adapters that stream their own signals (OpenCode 1.x's SSE) publish
        // straight onto the shared bus; file-based ones are served by
        // StatusFileSource.
        if let Some(rx) = runtime.subscribe() {
            let bus = self.bus.clone();
            std::thread::Builder::new()
                .name("agent-signal-forward".into())
                .spawn(move || {
                    for signal in rx {
                        bus.publish(signal);
                    }
                })
                .ok();
        }
        AgentLaunchPrep {
            tab_id,
            kind: kind.clone(),
            path: r.path.clone(),
            runtime,
            task: r
                .task_id
                .as_ref()
                .and_then(|tid| self.task_store.get(tid).cloned()),
            tasks_root: self.data_dir.join("tasks"),
            override_cmd,
            continue_next_agent: self.continue_next_agent,
            session: self
                .has_tmux
                .then(|| crate::tmux::session_name(&r.key, tab_id)),
        }
    }
}

/// The launch arguments that attach a task's `images` to `kind`'s first
/// prompt: Codex takes `-i <path>` per image, Pi `@<path>`. Other agents
/// (Claude Code among them) read them by path, from the brief.
pub(crate) fn attach_flags(kind: &AgentKind, images: &[PathBuf]) -> Vec<String> {
    images
        .iter()
        .flat_map(|image| {
            let path = image.to_string_lossy().into_owned();
            match kind {
                AgentKind::Codex => vec!["-i".to_string(), path],
                AgentKind::Pi => vec![format!("@{path}")],
                _ => Vec::new(),
            }
        })
        .collect()
}

/// The first user turn an agent tab opens with, passed to the CLI as its
/// positional prompt.
pub(crate) enum FirstTurn {
    /// Review Overview's follow-up chat: the report, on the review's model.
    Review(ReviewFollowup),
    /// A factory stage's instructions, after the launch `flags` that set the
    /// stage's model and effort. `unattended` for a stage of an `unattended`
    /// workflow only. `link`: the worktree's git link, checked before
    /// anything runs there.
    Stage {
        prompt: String,
        flags: Vec<String>,
        unattended: Option<Unattended>,
        link: Option<StageLink>,
    },
    /// The task's brief, given to its main agent (the coordinator, or the
    /// only project's agent) so it starts working on it. Only for an agent
    /// that [`takes_first_prompt`].
    Brief(String),
    /// An `oo` helper agent the user allowed: its opening prompt, on the
    /// command line when the launch can take it, else typed in once the
    /// agent is up (see [`super::oo_hub::HelperLaunch`]).
    Helper(super::oo_hub::HelperLaunch),
}

/// Whether `kind`'s CLI takes a first prompt as `-- <prompt>`. OpenCode's
/// positional argument is a directory, and the rest have no first-prompt
/// syntax we rely on: they keep the brief as task context only.
pub(crate) fn takes_first_prompt(kind: &AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::ClaudeCode | AgentKind::Codex | AgentKind::Pi
    )
}

/// Most bytes a brief may take, shell-quoted, to ride on the launch line
/// whole. tmux refuses a command over ~16 KB, and the line also carries the
/// agent's env and task-context args.
const MAX_INLINE_BRIEF: usize = 4096;

/// The first turn that starts an agent on `brief`: the brief itself, or for
/// one too long for the launch line, a pointer to its file at `path`. Claude
/// Code, Codex and Pi have the brief in their task context as well.
pub(crate) fn brief_turn(brief: &str, path: &Path) -> String {
    if crate::tmux::shell_quote(brief).len() <= MAX_INLINE_BRIEF {
        return brief.to_string();
    }
    format!(
        "Start on the user brief in your task context (also in {}).",
        crate::platform::OS.shell_path(path)
    )
}

/// Whether the agent of pane `key` is `task`'s main agent, the one its brief
/// goes to: the coordinator of a multi-project task, and the only project of
/// a single-project one.
pub(crate) fn brief_goes_to(task: &worktrees::Task, key: &str) -> bool {
    if super::coordinator::has_coordinator(task) {
        return key == a2a_broker::coordinator_pane_key(&task.id);
    }
    a2a_broker::parse_task_member_pane_key(key)
        .is_some_and(|(tid, member)| tid == task.id && member != a2a_broker::COORDINATOR_TENANT)
}

/// A factory stage's worktree, whose git link ([`super::factory_link::GitLink`])
/// the launch checks off the UI thread before it runs anything there: no
/// git command, and no agent. A wrong one launches nothing
/// ([`ResolvedLaunch::link_refused`]).
pub(crate) struct StageLink {
    /// The main checkout of the task's repository, the link is read from;
    /// `None` when it is no longer listed.
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) worktree: PathBuf,
}

impl StageLink {
    /// Check the worktree's link, then exclude the factory's `.harness/`
    /// files locally: the checked common git dir, or `Err` with the note
    /// the stage fails with when the link is wrong (nothing then runs).
    fn prepare(&self) -> Result<PathBuf, String> {
        let link = super::factory_link::GitLink::expect(self.repo_root.as_deref(), &self.worktree)?;
        link.check()?;
        if let Err(e) = GitWorktrees::new(SystemRunner).exclude_locally(&self.worktree, &[".harness/"]) {
            log::warn!("could not exclude .harness/ in {}: {e}", self.worktree.display());
        }
        Ok(link.common().to_path_buf())
    }
}

/// How a factory stage of an `unattended` workflow launches: with the
/// kind's no-prompt args in place of its default permission args, after its
/// folder is recorded as trusted in the agent's own config under `homes`
/// (nothing is recorded when they could not be found).
pub(crate) struct Unattended {
    pub(crate) homes: Option<super::factory_trust::AgentHomes>,
    /// Where the pre-trust the launch writes is noted, to be taken back
    /// ([`super::factory_trust::sweep`]).
    pub(crate) ledger: Option<PathBuf>,
}

/// `args`, an agent's default launch, with the kind's default permission
/// args replaced by its unattended ones (see [`agent_runtime::unattended_args`])
/// and, for Codex, the git paths a commit writes made writable (`git_dirs`:
/// the worktree's own git dir and its repo's common one). Unchanged for a
/// kind without an unattended mode, which a run refuses at start.
pub(crate) fn unattended_launch_args(
    kind: &AgentKind,
    args: &[String],
    git_dirs: Option<&(PathBuf, PathBuf)>,
) -> Vec<String> {
    let Some(mut out) = agent_runtime::unattended_args(kind) else {
        log::warn!("{kind} has no unattended mode; launching it as guarded");
        return args.to_vec();
    };
    let defaults = agent_runtime::default_invocation(kind).1;
    let rest = match args.get(..defaults.len()) {
        Some(head) if head.iter().zip(defaults).all(|(a, d)| a == d) => &args[defaults.len()..],
        _ => args,
    };
    if let Some((git_dir, common_dir)) = git_dirs {
        out.extend(agent_runtime::unattended_git_args(kind, git_dir, common_dir));
    }
    out.extend(rest.iter().cloned());
    out
}

/// The git dirs a commit from `dir` writes to: its own
/// (`--absolute-git-dir`) and the repo's common one (`--git-common-dir`),
/// the same folder for a main checkout. `None` when git cannot tell.
fn commit_git_dirs(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = os_compat::process::command("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--absolute-git-dir", "--git-common-dir"])
        .output();
    let out = match out {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            log::warn!(
                "could not find the git dirs of {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return None;
        }
        Err(e) => {
            log::warn!("could not find the git dirs of {}: {e}", dir.display());
            return None;
        }
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut dirs = text
        .lines()
        .filter(|line| !line.is_empty())
        // `--git-common-dir` may be relative to `dir`.
        .map(|line| super::factory_trust::real_path(&dir.join(line)));
    Some((dirs.next()?, dirs.next()?))
}

/// `found` (a worktree's own and common git dir, read at launch) when its
/// common dir is still the `verified` one and its own git dir is not that
/// common dir (a factory worktree is always a linked one, and its own is
/// never all of `.git`, hooks and config too); none otherwise, so Codex is
/// given no git root a changed link chose.
fn verified_git_dirs(found: Option<(PathBuf, PathBuf)>, verified: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    match (found, verified) {
        (Some((own, common)), Some(verified)) if common != verified => {
            log::warn!(
                "the git link of {} changed since the stage started ({}); no git folder is writable",
                own.display(),
                common.display()
            );
            None
        }
        (Some((own, common)), _) if own == common => {
            log::warn!(
                "{} is not a linked worktree's git folder; no git folder is writable",
                own.display()
            );
            None
        }
        (found, _) => found,
    }
}

impl FirstTurn {
    /// Put this turn on `command`, a launch of `kind`. A stage's turn goes
    /// through the kind's [`agent_runtime::stage_opener`], after its flags.
    /// The turn to type in once the agent is up, as one line, when the
    /// opener is [`agent_runtime::Opener::Typed`].
    pub(crate) fn apply(self, kind: &AgentKind, command: &mut agent_runtime::AgentCommand) -> Option<String> {
        match self {
            FirstTurn::Review(review) => review.apply(kind, command),
            FirstTurn::Stage { prompt, flags, .. } => {
                command.args.extend(flags);
                match agent_runtime::stage_opener(kind, &prompt) {
                    Some(agent_runtime::Opener::Args(args)) => command.args.extend(args),
                    // A line break would press Enter part way.
                    Some(agent_runtime::Opener::Typed) => return Some(prompt.replace(['\r', '\n'], " ")),
                    // A run refuses such a stage at start.
                    None => {
                        log::warn!("the factory cannot give {kind} a stage turn");
                        command.args.extend(["--".to_string(), prompt]);
                    }
                }
            }
            FirstTurn::Brief(brief) => command.args.extend(["--".to_string(), brief]),
            // Typed in once the agent is up when it can't ride the launch.
            FirstTurn::Helper(helper) => {
                if helper.inline {
                    command.args.extend(["--".to_string(), helper.prompt]);
                }
            }
        }
        None
    }

    /// The turn of a factory stage or a review follow-up: the session
    /// opens on it.
    fn opens_the_session(&self) -> bool {
        matches!(self, FirstTurn::Stage { .. } | FirstTurn::Review(_))
    }

    /// The user's own launch command (Settings → Agents) still runs: a
    /// helper whose prompt is typed in rather than passed on the command
    /// line launches exactly as the user configured the agent.
    fn keeps_command_override(&self) -> bool {
        matches!(self, FirstTurn::Helper(helper) if !helper.inline)
    }
}

/// Give `cmd`, a launch of `kind` that opens on `first`, the task context
/// at `path`. A kind that would take the context as its opening prompt
/// ([`agent_runtime::context_rides_opener`]) and opens on a stage's or a
/// review's turn gets only [`agent_runtime::HARNESS_TASK_CONTEXT`]: a CLI
/// takes one opening prompt, and the turn is the one that matters. A
/// stage's turn then names the file, after a blank line, or a space for a
/// turn that is typed in as one line. Every other launch gets the context
/// as [`agent_runtime::apply_task_context`] gives it.
fn give_task_context(
    cmd: &mut agent_runtime::AgentCommand,
    kind: &AgentKind,
    first: Option<&mut FirstTurn>,
    path: &Path,
) {
    match first {
        Some(first) if first.opens_the_session() && agent_runtime::context_rides_opener(kind) => {
            agent_runtime::set_task_context_env(cmd, path);
            if let FirstTurn::Stage { prompt, .. } = first {
                let typed = agent_runtime::stage_opener(kind, "") == Some(agent_runtime::Opener::Typed);
                let gap = if typed { " " } else { "\n\n" };
                *prompt = format!("{prompt}{gap}The task's context is in {}.", path.display());
            }
        }
        _ => agent_runtime::apply_task_context(cmd, kind, path),
    }
}

/// Captured UI-thread inputs for preparing an agent command on a worker thread.
pub(crate) struct AgentLaunchPrep {
    tab_id: u64,
    kind: AgentKind,
    path: PathBuf,
    runtime: Box<dyn agent_runtime::AgentRuntime>,
    task: Option<worktrees::Task>,
    tasks_root: PathBuf,
    override_cmd: Option<String>,
    continue_next_agent: bool,
    /// The tab's tmux session, when it has one: an agent whose hooks don't
    /// inherit the pane's env (Muse) is told it on its command line.
    session: Option<String>,
}

impl AgentLaunchPrep {
    /// Run filesystem-dependent setup (`on_spawn`, local git excludes, task
    /// context, `$PATH` lookup, and `prepare_launch`) off the UI thread.
    ///
    /// A missing CLI still falls back to a shell for an ordinary agent tab. A
    /// review follow-up does not: the report would never be applied, and the
    /// caller reports that the CLI is unavailable instead.
    ///
    /// A tab with a first turn starts a new conversation: it never continues
    /// the last one, and a user command override (which cannot take the
    /// prompt) is not used.
    pub(crate) fn resolve(self, first: Option<FirstTurn>) -> ResolvedLaunch {
        let kind_label = super::agents::agent_display(&self.kind);
        // A factory stage's git link first: nothing runs in a worktree
        // whose link was changed. Codex's writable git roots are built
        // from the common dir checked here, never from one read again.
        let git_common = match &first {
            Some(FirstTurn::Stage { link: Some(link), .. }) => match link.prepare() {
                Ok(common) => Some(common),
                Err(note) => {
                    return ResolvedLaunch {
                        command: None,
                        review_cli_missing: false,
                        link_refused: Some(note),
                        kind_label,
                        typed_turn: None,
                    };
                }
            },
            _ => None,
        };
        if let Err(e) = self.runtime.on_spawn(&self.path) {
            log::warn!(
                "{} setup failed for {}: {e}",
                self.kind,
                self.path.display()
            );
        }
        // The harness runs inside the user's own repository, so anything it
        // drops there would otherwise show up as uncommitted changes in their
        // project. Exclude locally rather than touching their .gitignore.
        // A coordinator's task folder is not a checkout (`.git` is a dir in
        // a main checkout, a file in a linked worktree; absent here).
        if self.path.join(".git").exists()
            && let Err(e) = GitWorktrees::new(SystemRunner)
                .exclude_locally(&self.path, self.runtime.ignored_paths())
        {
            log::warn!(
                "could not add local git excludes for {}: {e}",
                self.path.display()
            );
        }
        // Resolve the adapter command first so a prefs override can keep the
        // managed env (HARNESS_MANAGED / HARNESS_AGENT) that hooks need.
        let mut runtime_cmd = self.runtime.command(&self.path);
        if runtime_cmd.is_none() {
            // Installed since the app started (from the Agents tab, or a
            // terminal)? Its directory may not be on our PATH yet. This runs
            // off the UI thread, where refreshing may spawn a shell.
            crate::platform::refresh_path();
            runtime_cmd = self.runtime.command(&self.path);
        }
        let mut tab_env = vec![
            ("HARNESS_AGENT_TAB_ID".to_string(), self.tab_id.to_string()),
            (
                "HARNESS_AGENT_WORKTREE".to_string(),
                self.path.to_string_lossy().into_owned(),
            ),
        ];
        // The same value the terminal gives the tmux session.
        if let Some(session) = &self.session {
            tab_env.push(("HARNESS_REMOTE_SESSION".to_string(), session.clone()));
        }
        if let Some(cmd) = runtime_cmd.as_mut() {
            cmd.env.extend(tab_env.clone());
        }
        // An unattended stage: its folder is trusted before the agent
        // starts, and it launches with the kind's no-prompt args.
        if let Some(FirstTurn::Stage {
            unattended: Some(unattended),
            ..
        }) = &first
        {
            // An agent that is not installed launches nothing to trust for.
            if let Some(cmd) = runtime_cmd.as_mut() {
                if let Some(homes) = &unattended.homes {
                    match super::factory_trust::trust_worktree(
                        &self.kind,
                        homes,
                        &self.path,
                        unattended.ledger.as_deref(),
                    ) {
                        Ok(true) => {}
                        Ok(false) => log::warn!(
                            "{}'s config was left alone, so {} was not pre-trusted",
                            self.kind,
                            self.path.display()
                        ),
                        Err(e) => log::warn!("could not pre-trust {}: {e}", self.path.display()),
                    }
                }
                let git_dirs = match self.kind {
                    AgentKind::Codex => verified_git_dirs(commit_git_dirs(&self.path), git_common.as_deref()),
                    _ => None,
                };
                cmd.args = unattended_launch_args(&self.kind, &cmd.args, git_dirs.as_ref());
                // Antigravity (by flag) and Kimi (by env) trust the folder
                // for this launch only.
                let folder = super::factory_trust::real_path(&self.path);
                cmd.args.extend(agent_runtime::unattended_trust_args(&self.kind, &folder));
                cmd.env.extend(agent_runtime::unattended_trust_env(&self.kind));
            }
        }
        let runtime_env = runtime_cmd
            .as_ref()
            .map(|c| c.env.clone())
            .unwrap_or(tab_env);

        // Review follow-ups use the same installed CLI and model as the
        // report, and any first turn needs the structured command to carry
        // it. Free-form interactive overrides may select another model or
        // consume the initial prompt themselves.
        let override_cmd = self
            .override_cmd
            .filter(|_| first.as_ref().is_none_or(FirstTurn::keeps_command_override));

        // A task with several repos or a brief gives every agent its
        // context file. In a plain single-repo task the file (then only
        // about `oo`) goes just to agents that take it as a system prompt
        // and that `oo` covers (not a factory stage or a review chat), and
        // never through a command override, which could only pass it as a
        // first message.
        let oo_only = override_cmd.is_none()
            && agent_runtime::takes_system_prompt(&self.kind)
            && !super::oo_hub::first_turn_excludes_oo(first.as_ref());
        let context_path = self.task.as_ref().and_then(|task| {
            worktrees::ensure_task_agent_context_for(task, &self.tasks_root, oo_only)
                .ok()
                .flatten()
        });

        if let Some(cmd) = override_cmd {
            // Login + interactive: an override is a line the user typed, so it
            // has to resolve the way it would in their terminal — including
            // aliases and shell functions, which only exist once `.zshrc` runs.
            let launch = match &context_path {
                Some(path) => agent_runtime::shell_command_with_task_context(&cmd, path),
                None => cmd,
            };
            let (shell, args) = worktrees::interactive_login_command(&launch);
            let mut env = runtime_env;
            if let Some(path) = &context_path {
                env.retain(|(k, _)| k != agent_runtime::HARNESS_TASK_CONTEXT);
                env.push((
                    agent_runtime::HARNESS_TASK_CONTEXT.to_string(),
                    path.to_string_lossy().into_owned(),
                ));
            }
            return ResolvedLaunch {
                command: Some(self.runtime.prepare_launch(agent_runtime::AgentCommand {
                    program: shell.into(),
                    args,
                    env,
                    label: self.kind.as_str().to_string(),
                })),
                review_cli_missing: false,
                link_refused: None,
                kind_label,
                typed_turn: None,
            };
        }
        let review_cli_missing =
            matches!(first, Some(FirstTurn::Review(_))) && runtime_cmd.is_none();
        if review_cli_missing {
            log::info!(
                "{} not on PATH, so the review follow-up was not opened",
                self.kind
            );
        } else if runtime_cmd.is_none() {
            log::info!("{} not on PATH; falling back to a plain shell", self.kind);
        }
        let mut first = first;
        if let (Some(cmd), Some(path)) = (runtime_cmd.as_mut(), context_path.as_ref()) {
            give_task_context(cmd, &self.kind, first.as_mut(), path);
        }
        // A restart of a missing agent continues its last conversation in this
        // folder, where the CLI can scope that to the folder (see
        // `continue_args`). User overrides above are free-form lines and start
        // fresh, and so does a tab that opens with a first turn of its own.
        if first.is_none()
            && self.continue_next_agent
            && let Some(cmd) = runtime_cmd.as_mut()
            && let Some(args) = agent_runtime::continue_args(&self.kind, &cmd.args)
        {
            cmd.args = args;
        }
        // The task's attached images go on the command line only with a
        // first prompt of the task's (a factory stage's): without one they
        // would start a turn of only images. A plain tab finds their paths
        // in the brief, through the task context file; a review follow-up
        // is not the task's brief.
        // Every tab works on copies inside its worktree, which the brief
        // lists: the task folder is outside it, and Claude Code stops on a
        // permission or trust prompt to read there (which stalls an
        // unattended factory stage).
        let attachments = match &self.task {
            Some(task) => worktrees::mirror_attachments(&self.tasks_root, &task.slug, &self.path)
                .unwrap_or_else(|e| {
                    log::warn!("could not copy the task's images into {}: {e}", self.path.display());
                    Vec::new()
                }),
            None => Vec::new(),
        };
        let images = match first {
            Some(FirstTurn::Stage { .. } | FirstTurn::Brief(_)) => attachments,
            _ => Vec::new(),
        };
        let mut typed_turn = None;
        let command = runtime_cmd.map(|cmd| {
            let mut cmd = self.runtime.prepare_launch(cmd);
            cmd.args.extend(attach_flags(&self.kind, &images));
            if let Some(first) = first {
                typed_turn = first.apply(&self.kind, &mut cmd);
            }
            cmd
        });
        ResolvedLaunch {
            command,
            review_cli_missing,
            link_refused: None,
            kind_label,
            typed_turn,
        }
    }
}

/// What [`AgentLaunchPrep::resolve`] decided to run.
pub(crate) struct ResolvedLaunch {
    pub(crate) command: Option<agent_runtime::AgentCommand>,
    /// The follow-up CLI is not installed. The caller must not open a shell.
    pub(crate) review_cli_missing: bool,
    /// A factory stage's worktree git link is wrong, and why: nothing was
    /// run there. The caller must not open a shell, and fails the stage.
    pub(crate) link_refused: Option<String>,
    pub(crate) kind_label: String,
    /// A factory stage's turn for an agent that takes it typed in
    /// ([`agent_runtime::Opener::Typed`]), as one line, once it is up.
    pub(crate) typed_turn: Option<String>,
}

/// `HARNESS_*` for a project's plain worktree `entry`: the context its
/// setup scripts get (no task id, no home), for every tab of its pane.
/// Never its `oo` identity: that is minted per agent tab, at launch
/// ([`HarnessWorkspace::oo_launch_env`]), so a shell gets none.
pub(crate) fn plain_pane_env(entry: &worktrees::WorktreeEntry) -> Vec<(String, String)> {
    worktrees::HookEnv {
        repo_root: entry.repo_root.clone(),
        worktree: entry.path.clone(),
        branch: entry.branch.clone(),
        task_slug: entry.task_slug.clone(),
        task_id: None,
        home_worktree: None,
    }
    .to_map()
    .into_iter()
    .collect()
}

#[cfg(test)]
mod plain_pane_env_tests {
    use super::plain_pane_env;
    use std::path::PathBuf;

    #[test]
    fn a_plain_worktree_pane_gets_its_context_but_no_oo_identity() {
        let entry = worktrees::WorktreeEntry {
            id: "app/x".into(),
            repo: "app".into(),
            repo_root: PathBuf::from("/r/app"),
            branch: "feat/x".into(),
            task_slug: "x".into(),
            name: "X".into(),
            path: PathBuf::from("/wt/app/x"),
            session_file: None,
            avatar: worktrees::Avatar::from_slug("x"),
            pr_number: None,
            created_at: "1".into(),
            archived: false,
            agent_kind: Default::default(),
            task_id: None,
            archived_at: None,
        };
        let env: std::collections::HashMap<_, _> = plain_pane_env(&entry).into_iter().collect();
        assert_eq!(env["HARNESS_WORKTREE"], "/wt/app/x");
        assert_eq!(env["HARNESS_REPO_ROOT"], "/r/app");
        assert_eq!(env["HARNESS_BRANCH"], "feat/x");
        assert!(!env.contains_key("HARNESS_TASK_ID"));
        assert!(env.keys().all(|k| !k.starts_with("HARNESS_OO")), "{env:?}");
    }
}

#[cfg(test)]
mod main_resolve_tests {
    use super::{diff_base_ref, main_resolved};
    use crate::data::RepoView;
    use crate::workspace::DiffBase;
    use std::path::PathBuf;

    fn repo(head: &str) -> RepoView {
        RepoView {
            name: "app".into(),
            repo_root: PathBuf::from("/r/app"),
            head_branch: head.into(),
            compare_ref: "origin/master".into(),
            ahead: 0,
            behind: 0,
            dirty: 0,
            worktrees: vec![],
        }
    }

    #[test]
    fn main_checkout_compares_against_the_default_branch() {
        // A main checkout on a feature branch: "vs <default>" must measure
        // the branch, not collapse to HEAD (which is just Uncommitted again).
        let r = main_resolved(&repo("feat/ports-panel"));
        assert_eq!(r.compare_ref, "origin/master");
        assert_eq!(
            DiffBase::DefaultBranch.label(&r.compare_ref),
            "vs origin/master"
        );
        assert_ne!(
            diff_base_ref(DiffBase::DefaultBranch, &r.compare_ref),
            diff_base_ref(DiffBase::Uncommitted, &r.compare_ref),
            "the two menu choices must differ"
        );
    }
}

#[cfg(test)]
mod launch_prep_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct MissingCli;

    impl agent_runtime::AgentRuntime for MissingCli {
        fn kind(&self) -> AgentKind {
            AgentKind::Codex
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::Exact
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            None
        }
    }

    fn prep() -> AgentLaunchPrep {
        AgentLaunchPrep {
            tab_id: 3,
            kind: AgentKind::Codex,
            path: PathBuf::from("/tmp/openorchestra-missing-cli"),
            runtime: Box::new(MissingCli),
            task: None,
            tasks_root: PathBuf::from("/tmp"),
            override_cmd: None,
            continue_next_agent: false,
            session: None,
        }
    }

    #[test]
    fn a_missing_review_cli_is_not_a_shell() {
        let review = ReviewFollowup::new(&ReviewPreferences::default(), "report", &[], &[]);
        let resolved = prep().resolve(Some(FirstTurn::Review(review)));
        assert!(resolved.review_cli_missing);
        assert!(resolved.command.is_none());
        assert_eq!(resolved.kind_label, "Codex");
    }

    #[test]
    fn a_missing_cli_without_a_review_still_falls_back_to_a_shell() {
        let resolved = prep().resolve(None);
        assert!(!resolved.review_cli_missing);
        assert!(resolved.command.is_none());
    }

    /// An installed Claude Code launched as `claude --permission-mode auto`.
    struct InstalledClaude;

    impl agent_runtime::AgentRuntime for InstalledClaude {
        fn kind(&self) -> AgentKind {
            AgentKind::ClaudeCode
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::Exact
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(permission_mode_command())
        }
    }

    fn permission_mode_command() -> agent_runtime::AgentCommand {
        agent_runtime::AgentCommand {
            program: PathBuf::from("/usr/local/bin/claude"),
            args: vec!["--permission-mode".into(), "auto".into()],
            env: Vec::new(),
            label: "claude".into(),
        }
    }

    fn continuing_claude() -> AgentLaunchPrep {
        AgentLaunchPrep {
            tab_id: 4,
            kind: AgentKind::ClaudeCode,
            path: PathBuf::from("/tmp/openorchestra-installed-claude"),
            runtime: Box::new(InstalledClaude),
            task: None,
            tasks_root: PathBuf::from("/tmp"),
            override_cmd: None,
            continue_next_agent: true,
            session: None,
        }
    }

    fn stage_turn(flags: &[&str]) -> FirstTurn {
        FirstTurn::Stage {
            prompt: "Read and follow X.".into(),
            flags: flags.iter().map(|f| f.to_string()).collect(),
            unattended: None,
            link: None,
        }
    }

    fn claude_in(path: &Path) -> AgentLaunchPrep {
        AgentLaunchPrep {
            tab_id: 6,
            kind: AgentKind::ClaudeCode,
            path: path.to_path_buf(),
            runtime: Box::new(InstalledClaude),
            task: None,
            tasks_root: PathBuf::from("/tmp"),
            override_cmd: None,
            continue_next_agent: false,
            session: None,
        }
    }

    // Muse runs its hooks with a cleared environment, so its adapter puts
    // the tmux session on the hook's command line: the launch env carries it.
    #[test]
    fn a_tmux_tab_hands_its_session_to_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let mut prep = claude_in(dir.path());
        prep.session = Some("harness_wt_6".into());
        let cmd = prep.resolve(None).command.expect("installed");
        assert!(cmd
            .env
            .iter()
            .any(|(k, v)| k == "HARNESS_REMOTE_SESSION" && v == "harness_wt_6"));
        let cmd = claude_in(dir.path()).resolve(None).command.expect("installed");
        assert!(!cmd.env.iter().any(|(k, _)| k == "HARNESS_REMOTE_SESSION"));
    }

    fn unattended_turn(flags: &[&str], home: &Path) -> FirstTurn {
        let FirstTurn::Stage { prompt, flags, .. } = stage_turn(flags) else {
            unreachable!()
        };
        FirstTurn::Stage {
            prompt,
            flags,
            unattended: Some(Unattended {
                homes: Some(crate::workspace::factory_trust::AgentHomes::under(home)),
                ledger: None,
            }),
            link: None,
        }
    }

    /// An installed agent whose setup must not run.
    struct NoSetup;

    impl agent_runtime::AgentRuntime for NoSetup {
        fn kind(&self) -> AgentKind {
            AgentKind::ClaudeCode
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::Exact
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, path: &Path) -> std::io::Result<()> {
            panic!("set up in {}", path.display())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(permission_mode_command())
        }
    }

    #[test]
    fn a_stage_whose_git_link_is_wrong_launches_nothing() {
        use crate::workspace::factory_link::tests::Fixture;
        let f = Fixture::new();
        let linked = |f: &Fixture| FirstTurn::Stage {
            prompt: "Read and follow X.".into(),
            flags: Vec::new(),
            unattended: None,
            link: Some(StageLink {
                repo_root: Some(f.repo.clone()),
                worktree: f.wt.clone(),
            }),
        };
        let exclude = f.repo.join(".git").join("info").join("exclude");
        f.redirect();
        let refused = AgentLaunchPrep {
            path: f.wt.clone(),
            runtime: Box::new(NoSetup),
            ..claude_in(&f.wt)
        }
        .resolve(Some(linked(&f)));
        assert!(refused.command.is_none());
        assert_eq!(
            refused.link_refused,
            Some(format!(
                "the worktree's git link points somewhere else ({}); check {} and Retry",
                f.evil.join(".git").display(),
                f.wt.join(".git").display()
            ))
        );
        assert!(!std::fs::read_to_string(&exclude).unwrap_or_default().contains(".harness/"));
        // An intact link launches, with `.harness/` excluded first.
        let f = Fixture::new();
        let exclude = f.repo.join(".git").join("info").join("exclude");
        let launched = claude_in(&f.wt).resolve(Some(linked(&f)));
        assert_eq!(launched.link_refused, None);
        assert!(launched.command.is_some());
        assert!(std::fs::read_to_string(&exclude).unwrap().contains(".harness/"));
    }

    #[test]
    fn guarded_stage_keeps_todays_flags() {
        let worktree = tempfile::tempdir().unwrap();
        let command = claude_in(worktree.path())
            .resolve(Some(stage_turn(&["--model", "m"])))
            .command
            .expect("installed");
        assert_eq!(
            command.args,
            ["--permission-mode", "auto", "--model", "m", "--", "Read and follow X."]
        );
        // So does every tab outside the factory.
        let plain = claude_in(worktree.path())
            .resolve(None)
            .command
            .expect("installed");
        assert_eq!(plain.args, ["--permission-mode", "auto"]);
    }

    #[test]
    fn an_unattended_stage_swaps_only_the_permission_args() {
        let home = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let command = claude_in(worktree.path())
            .resolve(Some(unattended_turn(&["--model", "m"], home.path())))
            .command
            .expect("installed");
        assert_eq!(
            command.args,
            [
                "--permission-mode",
                "bypassPermissions",
                "--settings",
                r#"{"skipDangerousModePermissionPrompt":true}"#,
                "--model",
                "m",
                "--",
                "Read and follow X."
            ]
        );
        // Its folder was pre-trusted in the given home, before the launch.
        let config = std::fs::read_to_string(home.path().join(".claude.json")).unwrap();
        let key = crate::workspace::factory_trust::real_path(worktree.path());
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(
            config["projects"][key.to_string_lossy().as_ref()]["hasTrustDialogAccepted"],
            true
        );
    }

    #[test]
    fn an_agent_that_is_not_installed_is_not_pre_trusted() {
        let home = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let prep = AgentLaunchPrep {
            path: worktree.path().to_path_buf(),
            ..prep()
        };
        let resolved = prep.resolve(Some(unattended_turn(&[], home.path())));
        assert!(resolved.command.is_none());
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn unattended_launch_args_per_agent() {
        let owned = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let dirs = (PathBuf::from("/r/.git/worktrees/t"), PathBuf::from("/r/.git"));
        let dirs = Some(&dirs);
        // Each root as a TOML string, joined the way this platform joins paths.
        let toml = |p: &Path| format!("\"{}\"", p.display().to_string().replace('\\', "\\\\"));
        let common = Path::new("/r/.git");
        let roots = format!(
            "sandbox_workspace_write.writable_roots=[{}]",
            [
                toml(Path::new("/r/.git/worktrees/t")),
                toml(&common.join("objects")),
                toml(&common.join("refs")),
                toml(&common.join("logs")),
            ]
            .join(", ")
        );
        // Codex: the sandbox stays, approvals go, and the git dirs are
        // writable; what follows the defaults is kept.
        assert_eq!(
            unattended_launch_args(
                &AgentKind::Codex,
                &owned(&["--sandbox", "workspace-write", "--ask-for-approval", "on-request", "--no-daemon"]),
                dirs
            ),
            owned(&[
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "never",
                "-c",
                roots.as_str(),
                "--no-daemon"
            ])
        );
        // pi has no default args; its extension flags stay.
        assert_eq!(
            unattended_launch_args(&AgentKind::Pi, &owned(&["-e", "/x.ts"]), dirs),
            owned(&["--approve", "-e", "/x.ts"])
        );
        // An agent without the mode is left as it was.
        let other = AgentKind::Other("aider".into());
        assert_eq!(
            unattended_launch_args(&other, &owned(&["--x"]), dirs),
            owned(&["--x"])
        );
    }

    #[test]
    fn an_unattended_codex_can_write_its_repo_s_git_dir() {
        let repo = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(ok.success());
        let git_dir = crate::workspace::factory_trust::real_path(&repo.path().join(".git"));
        // A main checkout: its git dir is the common dir.
        assert_eq!(commit_git_dirs(repo.path()), Some((git_dir.clone(), git_dir.clone())));
        // A linked worktree: its own, inside the common one.
        let linked = repo.path().join("wt");
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["commit", "-q", "--allow-empty", "-m", "init"])
            .status()
            .unwrap();
        assert!(ok.success());
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["worktree", "add", "-q", "wt", "-b", "t"])
            .status()
            .unwrap();
        assert!(ok.success());
        assert_eq!(
            commit_git_dirs(&linked),
            Some((git_dir.join("worktrees").join("wt"), git_dir.clone()))
        );
        let not_a_repo = tempfile::tempdir().unwrap();
        assert!(commit_git_dirs(not_a_repo.path()).is_none());
        // Codex is given them only while the common dir is the one checked
        // at the stage's start.
        let found = commit_git_dirs(&linked);
        let common = git_dir.as_path();
        assert_eq!(verified_git_dirs(found.clone(), Some(common)), found);
        assert_eq!(verified_git_dirs(found.clone(), Some(Path::new("/elsewhere/.git"))), None);
        assert_eq!(verified_git_dirs(found.clone(), None), found);
        // A worktree whose `.git` file was pointed at the repo's own git
        // dir finds the right common dir, but would make all of `.git`
        // (its hooks and config) writable: no root at all.
        std::fs::write(linked.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
        let found = commit_git_dirs(&linked);
        assert_eq!(found, Some((git_dir.clone(), git_dir.clone())));
        assert_eq!(verified_git_dirs(found.clone(), Some(common)), None);
        assert_eq!(verified_git_dirs(found, None), None);
        let dirs = verified_git_dirs(commit_git_dirs(&linked), Some(common));
        let args = unattended_launch_args(&AgentKind::Codex, &[], dirs.as_ref());
        assert!(!args.iter().any(|a| a.contains("writable_roots")), "{args:?}");
    }

    #[test]
    fn guarded_runs_never_write_agent_config() {
        use crate::workspace::factory::stage_unattended;
        use ::factory::Permissions;
        let home = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let first = |permissions| {
            let FirstTurn::Stage { prompt, flags, .. } = stage_turn(&[]) else {
                unreachable!()
            };
            FirstTurn::Stage {
                prompt,
                flags,
                unattended: stage_unattended(
                    permissions,
                    || Some(crate::workspace::factory_trust::AgentHomes::under(home.path())),
                    None,
                ),
                link: None,
            }
        };
        // Guarded never even looks up the home.
        assert!(stage_unattended(Permissions::Guarded, || panic!("home looked up"), None).is_none());
        let guarded = claude_in(worktree.path())
            .resolve(Some(first(Permissions::Guarded)))
            .command
            .expect("installed");
        assert_eq!(guarded.args[..2], ["--permission-mode", "auto"]);
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        // Control: the same launch unattended does write there.
        claude_in(worktree.path()).resolve(Some(first(Permissions::Unattended)));
        assert!(home.path().join(".claude.json").exists());
    }

    #[test]
    fn first_turn_prompt_is_appended_after_a_double_dash() {
        let mut command = permission_mode_command();
        stage_turn(&[]).apply(&AgentKind::ClaudeCode, &mut command);
        assert_eq!(
            command.args,
            ["--permission-mode", "auto", "--", "Read and follow X."]
        );
    }

    #[test]
    fn a_stage_turn_puts_flags_before_the_prompt() {
        let mut command = permission_mode_command();
        stage_turn(&["--model", "m", "--effort", "high"]).apply(&AgentKind::ClaudeCode, &mut command);
        assert_eq!(
            command.args,
            [
                "--permission-mode",
                "auto",
                "--model",
                "m",
                "--effort",
                "high",
                "--",
                "Read and follow X."
            ]
        );
    }

    #[test]
    fn attach_flags_per_agent() {
        let images = [PathBuf::from("/oo/a.png"), PathBuf::from("/oo/b.jpg")];
        assert_eq!(
            attach_flags(&AgentKind::Codex, &images),
            ["-i", "/oo/a.png", "-i", "/oo/b.jpg"]
        );
        assert_eq!(attach_flags(&AgentKind::Pi, &images), ["@/oo/a.png", "@/oo/b.jpg"]);
        // Claude Code reads them by path, from the brief.
        assert!(attach_flags(&AgentKind::ClaudeCode, &images).is_empty());
        assert!(attach_flags(&AgentKind::OpenCode, &images).is_empty());
        assert!(attach_flags(&AgentKind::Codex, &[]).is_empty());
    }

    #[test]
    fn attach_flags_keep_odd_paths_whole() {
        let odd = PathBuf::from("/oo/tasks/t/attachments/it's a \"mock\" .png");
        let images = [odd.clone()];
        let codex = attach_flags(&AgentKind::Codex, &images);
        assert_eq!(codex, ["-i".to_string(), odd.to_string_lossy().into_owned()]);
        let pi = attach_flags(&AgentKind::Pi, &images);
        assert_eq!(pi, [format!("@{}", odd.display())]);
        // Each stays one argument on the pane's shell line.
        let mut command = permission_mode_command();
        command.args = pi.clone();
        let line = crate::tmux::agent_command_line(&command);
        assert!(line.contains(&crate::tmux::shell_quote(&pi[0])), "{line}");
    }

    /// An installed Codex launched as `codex`.
    struct InstalledCodex;

    impl agent_runtime::AgentRuntime for InstalledCodex {
        fn kind(&self) -> AgentKind {
            AgentKind::Codex
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::Exact
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(agent_runtime::AgentCommand {
                program: PathBuf::from("/usr/local/bin/codex"),
                args: Vec::new(),
                env: Vec::new(),
                label: "codex".into(),
            })
        }
    }

    /// An installed Antigravity launched as `agy --mode accept-edits`.
    struct InstalledAgy;

    impl agent_runtime::AgentRuntime for InstalledAgy {
        fn kind(&self) -> AgentKind {
            AgentKind::Antigravity
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::BestEffort
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            let (_, defaults) = agent_runtime::default_invocation(&AgentKind::Antigravity);
            Some(agent_runtime::AgentCommand {
                program: PathBuf::from("/usr/local/bin/agy"),
                args: defaults.iter().map(|s| s.to_string()).collect(),
                env: Vec::new(),
                label: "agy".into(),
            })
        }
    }

    /// A one-project task `t` of `kind` under `tasks_root`, with a brief
    /// when `brief` (so its agents get a context file).
    fn task_with_brief(kind: AgentKind, tasks_root: &Path, brief: bool) -> worktrees::Task {
        if brief {
            worktrees::write_task_brief(tasks_root, "t", "Fix the login.", &[]).unwrap();
        }
        worktrees::Task {
            archived_at: None,
            id: "t".into(),
            name: "t".into(),
            slug: "t".into(),
            home_repo: "app".into(),
            members: vec![member("app")],
            agent_kind: kind,
            created_at: "0".into(),
            archived: false,
        }
    }

    fn agy_in(path: &Path, tasks_root: &Path, brief: bool) -> AgentLaunchPrep {
        AgentLaunchPrep {
            tab_id: 7,
            kind: AgentKind::Antigravity,
            path: path.to_path_buf(),
            runtime: Box::new(InstalledAgy),
            task: Some(task_with_brief(AgentKind::Antigravity, tasks_root, brief)),
            tasks_root: tasks_root.to_path_buf(),
            override_cmd: None,
            continue_next_agent: false,
            session: None,
        }
    }

    fn context_env(command: &agent_runtime::AgentCommand) -> Option<&str> {
        command
            .env
            .iter()
            .find(|(k, _)| k == agent_runtime::HARNESS_TASK_CONTEXT)
            .map(|(_, v)| v.as_str())
    }

    // `agy` takes one opening prompt: a stage's turn is it, and the task
    // context, which a plain tab opens on, is pointed to from the turn.
    #[test]
    fn an_antigravity_stage_opens_on_one_turn() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let header = "OpenOrchestra task context";
        let opens = |args: &[String]| args.iter().filter(|a| *a == "-i").count();
        // No context file: the launch line alone.
        let command = agy_in(worktree.path(), tasks_root.path(), false)
            .resolve(Some(stage_turn(&["--effort", "high"])))
            .command
            .expect("installed");
        assert_eq!(
            command.args,
            ["--mode", "accept-edits", "--effort", "high", "-i", "Read and follow X."]
        );
        assert_eq!(context_env(&command), None);
        // With one: still one `-i`, its text the launch line and a pointer.
        let command = agy_in(worktree.path(), tasks_root.path(), true)
            .resolve(Some(stage_turn(&["--effort", "high"])))
            .command
            .expect("installed");
        let context = context_env(&command).expect("the env names the context file").to_string();
        assert!(context.ends_with("agent-context.md"), "{context}");
        assert_eq!(opens(&command.args), 1, "{:?}", command.args);
        assert_eq!(
            command.args,
            [
                "--mode".to_string(),
                "accept-edits".to_string(),
                "--effort".to_string(),
                "high".to_string(),
                "-i".to_string(),
                format!("Read and follow X.\n\nThe task's context is in {context}."),
            ]
        );
        assert!(!command.args.iter().any(|a| a.starts_with(header)), "{:?}", command.args);
        // Control: a plain Antigravity tab still opens on the context.
        let plain = agy_in(worktree.path(), tasks_root.path(), true)
            .resolve(None)
            .command
            .expect("installed");
        assert_eq!(opens(&plain.args), 1, "{:?}", plain.args);
        assert!(plain.args.last().unwrap().starts_with(header), "{:?}", plain.args);
    }

    // Claude Code takes the context as a system prompt: its stage turn is
    // the launch line alone, as before.
    #[test]
    fn a_claude_stage_keeps_its_context_flag_and_turn() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let prep = AgentLaunchPrep {
            task: Some(task_with_brief(AgentKind::ClaudeCode, tasks_root.path(), true)),
            tasks_root: tasks_root.path().to_path_buf(),
            ..claude_in(worktree.path())
        };
        let command = prep.resolve(Some(stage_turn(&[]))).command.expect("installed");
        let context = context_env(&command).expect("context file").to_string();
        assert_eq!(
            command.args,
            [
                "--permission-mode",
                "auto",
                "--append-system-prompt-file",
                context.as_str(),
                "--",
                "Read and follow X."
            ]
        );
    }

    #[test]
    fn an_unattended_antigravity_stage_trusts_its_folder_for_the_launch() {
        let home = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let command = agy_in(worktree.path(), tasks_root.path(), false)
            .resolve(Some(unattended_turn(&["--model", "m"], home.path())))
            .command
            .expect("installed");
        let real = crate::workspace::factory_trust::real_path(worktree.path());
        let settings = serde_json::json!({ "trustedWorkspaces": [real.to_string_lossy()] }).to_string();
        assert_eq!(
            command.args,
            [
                "--dangerously-skip-permissions",
                "--settings",
                settings.as_str(),
                "--model",
                "m",
                "-i",
                "Read and follow X."
            ]
        );
        assert!(!command.args.iter().any(|a| a == "accept-edits"), "{:?}", command.args);
        // Nothing is written to any agent's config for it.
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        // Guarded asks: no `--settings`.
        let guarded = agy_in(worktree.path(), tasks_root.path(), false)
            .resolve(Some(stage_turn(&["--model", "m"])))
            .command
            .expect("installed");
        assert!(!guarded.args.iter().any(|a| a == "--settings"), "{:?}", guarded.args);
        assert_eq!(guarded.args[..2], ["--mode", "accept-edits"]);
    }

    /// An installed Muse whose hooks overlay is built as its adapter builds
    /// it: the shim materialized under `state`, and no settings file of the
    /// owner's read (`settings` names one that does not exist).
    struct InstalledMuse {
        inner: agent_runtime::MuseRuntime,
        settings: PathBuf,
    }

    impl agent_runtime::AgentRuntime for InstalledMuse {
        fn kind(&self) -> AgentKind {
            AgentKind::Muse
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::BestEffort
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::StatusFile
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            self.inner.materialize_shim().map(|_| ())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(agent_runtime::AgentCommand {
                program: PathBuf::from("/usr/local/bin/muse"),
                args: Vec::new(),
                env: Vec::new(),
                label: "muse".into(),
            })
        }
        fn prepare_launch(&self, command: agent_runtime::AgentCommand) -> agent_runtime::AgentCommand {
            self.inner.prepare_launch_with(command, std::slice::from_ref(&self.settings))
        }
    }

    /// An installed OpenCode, put behind its launcher as its adapter does
    /// (when `node` is on PATH), with its shims under `state`.
    struct InstalledOpenCode {
        inner: agent_runtime::OpenCodeRuntime,
    }

    impl agent_runtime::AgentRuntime for InstalledOpenCode {
        fn kind(&self) -> AgentKind {
            AgentKind::OpenCode
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::Exact
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::StatusFile
        }
        fn on_spawn(&self, worktree: &Path) -> std::io::Result<()> {
            self.inner.on_spawn(worktree)
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(agent_runtime::AgentCommand {
                program: PathBuf::from("/usr/local/bin/opencode"),
                args: Vec::new(),
                env: Vec::new(),
                label: "opencode".into(),
            })
        }
        fn prepare_launch(&self, command: agent_runtime::AgentCommand) -> agent_runtime::AgentCommand {
            self.inner.prepare_launch(command)
        }
    }

    /// A launch of `kind` through `runtime` in `path`, for task `t`.
    fn prep_of(
        kind: AgentKind,
        runtime: Box<dyn agent_runtime::AgentRuntime>,
        path: &Path,
        tasks_root: &Path,
        brief: bool,
    ) -> AgentLaunchPrep {
        AgentLaunchPrep {
            tab_id: 8,
            task: Some(task_with_brief(kind.clone(), tasks_root, brief)),
            kind,
            path: path.to_path_buf(),
            runtime,
            tasks_root: tasks_root.to_path_buf(),
            override_cmd: None,
            continue_next_agent: false,
            session: None,
        }
    }

    fn muse_in(path: &Path, tasks_root: &Path, brief: bool, state: &Path) -> AgentLaunchPrep {
        let runtime = InstalledMuse {
            inner: agent_runtime::MuseRuntime::new(state),
            settings: state.join("no-muse-settings.json"),
        };
        prep_of(AgentKind::Muse, Box::new(runtime), path, tasks_root, brief)
    }

    fn opencode_in(path: &Path, tasks_root: &Path, brief: bool, state: &Path) -> AgentLaunchPrep {
        let runtime = InstalledOpenCode {
            inner: agent_runtime::OpenCodeRuntime::with_endpoint(path, "127.0.0.1", 4096).with_state_dir(state),
        };
        prep_of(AgentKind::OpenCode, Box::new(runtime), path, tasks_root, brief)
    }

    /// A stage turn with the flags the factory gives `kind` for model `m`
    /// and effort `high`, unattended when `home` is given.
    fn stage_turn_for(kind: &AgentKind, home: Option<&Path>) -> FirstTurn {
        let flags = crate::workspace::factory::stage_flags(kind, Some("m"), Some("high"));
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        match home {
            Some(home) => unattended_turn(&flags, home),
            None => stage_turn(&flags),
        }
    }

    // Muse takes one opening prompt, `-- <turn>`, last: its hooks overlay
    // stays in front, then its own args and the stage's flags. The task
    // context, which a plain Muse tab opens on, is pointed to from the turn.
    #[test]
    fn a_muse_stage_opens_on_one_turn_after_its_overlay_and_flags() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let header = "OpenOrchestra task context";
        let command = muse_in(worktree.path(), tasks_root.path(), true, state.path())
            .resolve(Some(stage_turn_for(&AgentKind::Muse, Some(home.path()))))
            .command
            .expect("installed");
        let context = context_env(&command).expect("the env names the context file").to_string();
        assert_eq!(command.args[0], "-c", "{:?}", command.args);
        assert!(command.args[1].starts_with("hooks="), "{:?}", command.args);
        assert_eq!(
            command.args[2..],
            [
                "--disable-approval".to_string(),
                "--disable-sandbox".to_string(),
                "--trust-workspace".to_string(),
                "--model".to_string(),
                "m".to_string(),
                "--reasoning-effort".to_string(),
                "high".to_string(),
                "--".to_string(),
                format!("Read and follow X.\n\nThe task's context is in {context}."),
            ]
        );
        assert!(!command.args.iter().any(|a| a.starts_with(header)), "{:?}", command.args);
        // Muse's trust rides its args: nothing is written for it.
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        // Guarded, no context file: Muse's own defaults (none), the flags,
        // then the turn.
        let no_brief = tempfile::tempdir().unwrap();
        let guarded = muse_in(worktree.path(), no_brief.path(), false, state.path())
            .resolve(Some(stage_turn_for(&AgentKind::Muse, None)))
            .command
            .expect("installed");
        assert_eq!(
            guarded.args[2..],
            ["--model", "m", "--reasoning-effort", "high", "--", "Read and follow X."]
        );
        // Control: a plain Muse tab still opens on the context.
        let plain = muse_in(worktree.path(), tasks_root.path(), true, state.path())
            .resolve(None)
            .command
            .expect("installed");
        assert!(plain.args.last().unwrap().starts_with(header), "{:?}", plain.args);
    }

    // OpenCode's positional argument is a folder: its stage turn is
    // `--prompt <turn>`, after the launcher and `--auto`, with no model or
    // effort, and the context only pointed to.
    #[test]
    fn an_opencode_stage_opens_on_its_prompt_flag() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let header = "OpenOrchestra task context";
        // After the launcher, when `node` runs it.
        let own_args = |command: &agent_runtime::AgentCommand| -> Vec<String> {
            if command.program.ends_with("opencode") {
                return command.args.clone();
            }
            assert!(command.args[0].ends_with("opencode-remote-launch.mjs"), "{:?}", command.args);
            assert!(command.args[1].ends_with("opencode"), "{:?}", command.args);
            command.args[2..].to_vec()
        };
        let command = opencode_in(worktree.path(), tasks_root.path(), true, state.path())
            .resolve(Some(stage_turn_for(&AgentKind::OpenCode, Some(home.path()))))
            .command
            .expect("installed");
        let context = context_env(&command).expect("the env names the context file").to_string();
        assert_eq!(
            own_args(&command),
            [
                "--auto".to_string(),
                "--prompt".to_string(),
                format!("Read and follow X.\n\nThe task's context is in {context}."),
            ]
        );
        assert!(!command.args.iter().any(|a| a.starts_with(header)), "{:?}", command.args);
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        // Guarded, no context file: the turn alone.
        let no_brief = tempfile::tempdir().unwrap();
        let guarded = opencode_in(worktree.path(), no_brief.path(), false, state.path())
            .resolve(Some(stage_turn_for(&AgentKind::OpenCode, None)))
            .command
            .expect("installed");
        assert_eq!(own_args(&guarded), ["--prompt", "Read and follow X."]);
        // Control: a plain OpenCode tab still gets the context as before.
        let plain = opencode_in(worktree.path(), tasks_root.path(), true, state.path())
            .resolve(None)
            .command
            .expect("installed");
        assert!(plain.args.last().unwrap().starts_with(header), "{:?}", plain.args);
    }

    /// An installed Kimi, launched as `kimi`.
    struct InstalledKimi;

    impl agent_runtime::AgentRuntime for InstalledKimi {
        fn kind(&self) -> AgentKind {
            AgentKind::Kimi
        }
        fn fidelity(&self) -> agent_runtime::WaitFidelity {
            agent_runtime::WaitFidelity::TerminalOnly
        }
        fn signal_kind(&self) -> agent_runtime::SignalKind {
            agent_runtime::SignalKind::None
        }
        fn on_spawn(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn command(&self, _: &Path) -> Option<agent_runtime::AgentCommand> {
            Some(agent_runtime::AgentCommand {
                program: PathBuf::from("/usr/local/bin/kimi"),
                args: Vec::new(),
                env: Vec::new(),
                label: "kimi".into(),
            })
        }
    }

    fn kimi_in(path: &Path, tasks_root: &Path, brief: bool) -> AgentLaunchPrep {
        prep_of(AgentKind::Kimi, Box::new(InstalledKimi), path, tasks_root, brief)
    }

    fn trust_env(command: &agent_runtime::AgentCommand) -> Option<&str> {
        command
            .env
            .iter()
            .find(|(k, _)| k == "KIMI_CODE_TRUST_WORKSPACE")
            .map(|(_, v)| v.as_str())
    }

    // Kimi's TUI takes no opening prompt: a stage launches it with its
    // flags only, and its turn, one line naming the context file, is typed
    // in once it is up. Unattended, it trusts its folder for this launch
    // (by env) and in its own store.
    #[test]
    fn a_kimi_stage_launches_bare_and_types_its_turn() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let resolved = kimi_in(worktree.path(), tasks_root.path(), true)
            .resolve(Some(stage_turn_for(&AgentKind::Kimi, Some(home.path()))));
        let command = resolved.command.expect("installed");
        let context = context_env(&command).expect("the env names the context file").to_string();
        assert_eq!(command.args, ["--auto", "-m", "m"]);
        assert_eq!(trust_env(&command), Some("1"));
        assert_eq!(
            resolved.typed_turn,
            Some(format!("Read and follow X. The task's context is in {context}."))
        );
        let folder = crate::workspace::factory_trust::real_path(worktree.path());
        let trust_file = home
            .path()
            .join(".kimi-code")
            .join("workspace-trust")
            .join(agent_runtime::kimi_trust_file_name(&folder.to_string_lossy()));
        assert!(trust_file.exists(), "{}", trust_file.display());
        // Guarded, no context file: the turn alone, and no trust of ours.
        let no_brief = tempfile::tempdir().unwrap();
        let guarded = kimi_in(worktree.path(), no_brief.path(), false)
            .resolve(Some(stage_turn_for(&AgentKind::Kimi, None)));
        let command = guarded.command.expect("installed");
        assert_eq!(command.args, ["-m", "m"]);
        assert_eq!(trust_env(&command), None);
        assert_eq!(guarded.typed_turn.as_deref(), Some("Read and follow X."));
        // A turn with line breaks is typed as one line: Enter would send it
        // part way.
        let turn = FirstTurn::Stage {
            prompt: "Read\nand\r\nfollow X.".into(),
            flags: Vec::new(),
            unattended: None,
            link: None,
        };
        let typed = kimi_in(worktree.path(), no_brief.path(), false).resolve(Some(turn)).typed_turn;
        assert_eq!(typed.as_deref(), Some("Read and  follow X."));
        // Every other agent's turn rides its launch line.
        let claude = claude_in(worktree.path()).resolve(Some(stage_turn(&[])));
        assert_eq!(claude.typed_turn, None);
    }

    // Kimi refuses `--system-prompt`: a Kimi tab in a task with a context
    // file launched nothing. It now gets the context file in the env only.
    #[test]
    fn a_kimi_tab_with_a_context_file_launches() {
        let worktree = tempfile::tempdir().unwrap();
        let tasks_root = tempfile::tempdir().unwrap();
        let resolved = kimi_in(worktree.path(), tasks_root.path(), true).resolve(None);
        let command = resolved.command.expect("installed");
        assert!(command.args.is_empty(), "{:?}", command.args);
        let context = context_env(&command).expect("the env names the context file");
        assert!(context.ends_with("agent-context.md"), "{context}");
        assert_eq!(trust_env(&command), None);
        assert_eq!(resolved.typed_turn, None);
    }

    #[test]
    fn a_task_s_images_reach_codex_only_with_a_first_prompt() {
        let tasks_root = tempfile::tempdir().unwrap();
        let saved = worktrees::save_attachments(
            tasks_root.path(),
            "t",
            &[worktrees::Attachment::Bytes {
                name: "pasted-1.png".into(),
                data: b"png".to_vec(),
            }],
        )
        .unwrap();
        // The agent gets the copy in its worktree, not the task folder's.
        let worktree = tempfile::tempdir().unwrap();
        let copy = worktree
            .path()
            .join(".harness")
            .join("attachments")
            .join("pasted-1.png");
        let image = copy.to_string_lossy().into_owned();
        assert_ne!(saved[0], copy);
        let task = worktrees::Task {
            archived_at: None,
            id: "t".into(),
            name: "t".into(),
            slug: "t".into(),
            home_repo: "app".into(),
            members: Vec::new(),
            agent_kind: AgentKind::Codex,
            created_at: "now".into(),
            archived: false,
        };
        let prep = |continue_next_agent| AgentLaunchPrep {
            tab_id: 5,
            kind: AgentKind::Codex,
            path: worktree.path().to_path_buf(),
            runtime: Box::new(InstalledCodex),
            task: Some(task.clone()),
            tasks_root: tasks_root.path().to_path_buf(),
            override_cmd: None,
            continue_next_agent,
            session: None,
        };
        let staged = prep(false)
            .resolve(Some(stage_turn(&["-c", "model=\"m\""])))
            .command
            .expect("installed");
        assert!(
            staged.args.ends_with(&[
                "-i".into(),
                image.clone(),
                "-c".into(),
                "model=\"m\"".into(),
                "--".into(),
                "Read and follow X.".into()
            ]),
            "{:?}",
            staged.args
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"png");
        // A plain tab has no prompt for them: the brief names them.
        let plain = prep(false).resolve(None).command.expect("installed");
        assert!(
            !plain.args.iter().any(|a| a == "-i" || a == &image),
            "{:?}",
            plain.args
        );
        // A review follow-up is not the task's brief.
        let review = ReviewFollowup::new(&ReviewPreferences::default(), "report", &[], &[]);
        let reviewed = prep(false)
            .resolve(Some(FirstTurn::Review(review)))
            .command
            .expect("installed");
        assert!(!reviewed.args.contains(&image), "{:?}", reviewed.args);
    }

    #[test]
    fn a_brief_is_the_agents_first_turn() {
        let brief = "Fix the login.\nKeep \"remember me\" and Omar's 'quick' path.";
        let command = continuing_claude()
            .resolve(Some(FirstTurn::Brief(brief.into())))
            .command
            .expect("installed");
        assert!(
            command.args.ends_with(&["--".into(), brief.into()]),
            "{:?}",
            command.args
        );
        // A brief starts the task: it never continues an older conversation.
        assert!(
            !command.args.iter().any(|a| a == "--continue"),
            "{:?}",
            command.args
        );
    }

    #[test]
    fn a_helper_launches_as_configured_with_its_prompt() {
        let helper = |inline: bool| {
            FirstTurn::Helper(super::super::oo_hub::HelperLaunch {
                prompt: "You are a helper agent for api.".into(),
                inline,
                mark: crate::panes_state::HelperMark {
                    hub_tab: "oo-helper-1".into(),
                    label: "claude helper".into(),
                    helper_of: ("t".into(), "3".into()),
                    of_name: "api".into(),
                    prompt_file: None,
                },
                env: Vec::new(),
            })
        };
        // On the command line: the default launch plus `-- <prompt>`, and
        // never a continued conversation.
        let command = continuing_claude()
            .resolve(Some(helper(true)))
            .command
            .expect("installed");
        assert!(
            command
                .args
                .ends_with(&["--".into(), "You are a helper agent for api.".into()]),
            "{:?}",
            command.args
        );
        assert!(!command.args.iter().any(|a| a == "--continue"), "{:?}", command.args);
        // Typed in later (an agent with no first-prompt syntax): not on
        // the command line.
        let command = continuing_claude()
            .resolve(Some(helper(false)))
            .command
            .expect("installed");
        assert!(!command.args.iter().any(|a| a.contains("helper agent")), "{:?}", command.args);
        // Typed in later: the user's own command runs as they set it, with
        // no prompt and nothing added.
        let configured = AgentLaunchPrep {
            override_cmd: Some("my-claude --fast".into()),
            ..continuing_claude()
        };
        let command = configured
            .resolve(Some(helper(false)))
            .command
            .expect("override");
        let line = command.args.join(" ");
        assert!(line.contains("my-claude --fast"), "{line}");
        assert!(!line.contains("helper agent"), "{line}");
        assert!(!line.contains("--continue"), "{line}");
    }

    #[test]
    fn a_long_brief_is_pointed_to_not_pasted() {
        let path = Path::new("/tasks/t/brief.md");
        let short = "Fix the login.\nKeep 'remember me'.";
        assert_eq!(brief_turn(short, path), short);
        // tmux refuses a launch line over ~16 KB, and the line carries the
        // env and context args too: a long brief goes as a pointer.
        let long = "Fix the login flow. ".repeat(400);
        let turn = brief_turn(&long, path);
        assert!(turn.len() < 300, "{turn}");
        assert!(turn.contains("/tasks/t/brief.md"), "{turn}");
        // Quotes count as tmux sees them: each `'` grows to `'\''`.
        let quoted = "'".repeat(1500);
        assert_ne!(brief_turn(&quoted, path), quoted);
    }

    #[test]
    fn only_some_agents_take_a_brief_as_their_first_turn() {
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Pi] {
            assert!(takes_first_prompt(&kind), "{kind}");
        }
        // OpenCode's positional argument is a directory; the others have no
        // first-prompt syntax we know. They keep the brief as context.
        for kind in [
            AgentKind::OpenCode,
            AgentKind::Kimi,
            AgentKind::Grok,
            AgentKind::Muse,
            AgentKind::Antigravity,
            AgentKind::Other("cursor".into()),
        ] {
            assert!(!takes_first_prompt(&kind), "{kind}");
        }
    }

    fn member(repo: &str) -> worktrees::TaskMember {
        worktrees::TaskMember {
            repo: repo.into(),
            worktree_id: format!("{repo}/t"),
            path: PathBuf::from(format!("/wt/{repo}/t")),
            branch: "feat/t".into(),
        }
    }

    fn task_of(members: Vec<worktrees::TaskMember>) -> worktrees::Task {
        worktrees::Task {
            archived_at: None,
            id: "t".into(),
            name: "t".into(),
            slug: "t".into(),
            home_repo: members[0].repo.clone(),
            members,
            agent_kind: AgentKind::ClaudeCode,
            created_at: "0".into(),
            archived: false,
        }
    }

    #[test]
    fn the_brief_goes_to_the_coordinator_of_a_multi_project_task() {
        let task = task_of(vec![member("api"), member("web")]);
        assert!(brief_goes_to(&task, &a2a_broker::coordinator_pane_key("t")));
        assert!(!brief_goes_to(&task, &a2a_broker::task_member_pane_key("t", "api/t")));
        assert!(!brief_goes_to(&task, &a2a_broker::coordinator_pane_key("other")));
    }

    #[test]
    fn the_brief_goes_to_the_only_project_of_a_single_project_task() {
        let task = task_of(vec![member("api")]);
        assert!(brief_goes_to(&task, &a2a_broker::task_member_pane_key("t", "api/t")));
        assert!(!brief_goes_to(&task, &a2a_broker::task_member_pane_key("other", "api/t")));
        assert!(!brief_goes_to(&task, "main:api"));
    }

    #[test]
    fn a_first_turn_never_continues_the_last_conversation() {
        // Control: without a first turn, a restart continues.
        let plain = continuing_claude()
            .resolve(None)
            .command
            .expect("installed");
        assert!(plain.args.iter().any(|a| a == "--continue"));

        let first = stage_turn(&[]);
        let command = continuing_claude()
            .resolve(Some(first))
            .command
            .expect("installed");
        assert!(
            !command
                .args
                .iter()
                .any(|a| a == "--continue" || a == "resume"),
            "{:?}",
            command.args
        );
        assert!(
            command
                .args
                .ends_with(&["--".into(), "Read and follow X.".into()])
        );
    }
}
