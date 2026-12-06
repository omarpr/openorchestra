//! Git worktree operations + status/diff, behind the [`CommandRunner`] trait.
//!
//! All git invocations run with `cwd` set to the relevant directory (repo root
//! for worktree management, the worktree itself for status/diff) rather than
//! `-C`, so the scripted test runner sees plain arg lists.
//!
//! Diff base is the merge-base with the repo's default branch (§6.1 D10), so the
//! panel always shows "what this task changes". The diff is taken against the
//! *working tree* (merge-base → working tree), capturing both committed and
//! uncommitted work in the task.

use std::path::{Path, PathBuf};

use crate::runner::{CommandOutput, CommandRunner};

/// Global options for background, read-only git queries (see `git_ro`).
/// Public because other crates' read-only git calls on a checkout run the
/// same way: a repo's own config must not get to run its fsmonitor or hooks.
pub const READ_ONLY_HARDENING: &[&str] = &[
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.pager=cat",
];

/// Whether `r` may be handed to git as a revision. A ref that starts with `-`
/// would be parsed as an option instead (`--output=<path>` makes `git diff`
/// write a file), and git's own ref names can never start with one, so any
/// such value is a poisoned symref or config, never a real ref.
pub fn is_safe_ref(r: &str) -> bool {
    !r.is_empty() && !r.starts_with('-')
}

/// How [`GitWorktrees::rebase_onto`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseOutcome {
    /// The base was already in the branch's history; nothing ran.
    UpToDate,
    /// The branch was replayed onto the base.
    Rebased,
    /// The replay stopped on conflicts in these files. From
    /// [`GitWorktrees::rebase_onto`] and [`GitWorktrees::rebase_onto_from`]
    /// it was aborted, the worktree back where it started; from
    /// [`GitWorktrees::rebase_onto_keep_conflict`] it is left stopped, the
    /// conflicts in place.
    Conflict { files: Vec<String> },
}

/// Aggregate git status for a worktree card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitStatus {
    /// Number of changed paths in `git status --porcelain` (staged+unstaged).
    pub dirty_files: usize,
    /// Commits on HEAD not on upstream.
    pub ahead: usize,
    /// Commits on upstream not on HEAD.
    pub behind: usize,
}

/// Whether a branch's commits have reached its remote, for the diff surface's
/// push control.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PushState {
    /// The tracking branch, e.g. `origin/feat-x`. `None` means this branch has
    /// never been published, so pushing it is a `-u` publish rather than an
    /// update.
    pub upstream: Option<String>,
    /// Commits a push would send. Zero means there is nothing to offer.
    pub unpushed: usize,
}

/// The kind of change for a file in the diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
    Other,
}

impl Change {
    /// Single-letter badge for the diff panel (M/A/D/R).
    pub fn badge(self) -> char {
        match self {
            Change::Added => 'A',
            Change::Modified => 'M',
            Change::Deleted => 'D',
            Change::Renamed => 'R',
            Change::Other => '?',
        }
    }

    fn from_name_status(token: &str) -> Self {
        match token.chars().next() {
            Some('A') => Change::Added,
            Some('M') => Change::Modified,
            Some('D') => Change::Deleted,
            Some('R') => Change::Renamed,
            _ => Change::Other,
        }
    }
}

/// One changed file in the diff panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub change: Change,
    pub adds: usize,
    pub dels: usize,
    /// Untracked — git never lists it in a range diff, so fetching its body
    /// needs `--no-index` against `/dev/null` rather than `diff <base>`.
    /// The viewer cannot infer this from [`Change::Added`], which a staged new
    /// file also reports.
    pub untracked: bool,
    /// The path this file had at the base, when it was renamed.
    ///
    /// Needed because bodies are fetched per path: `git diff <base> -- <new>`
    /// alone cannot see a rename — at the base nothing existed under that name,
    /// so the whole file reads as an addition. Both ends have to be named for
    /// git to pair them back up.
    pub renamed_from: Option<String>,
    /// Git treats the file as binary: numstat's `-` columns for a tracked
    /// file, a NUL byte in the first block for an untracked one. Its counts
    /// are then zero, which the viewer must not show as "nothing changed".
    pub binary: bool,
}

/// A worktree's diff against its merge-base.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    /// The merge-base commit the diff is taken against (empty if it could not
    /// be resolved — e.g. a fresh repo with no default branch).
    pub base: String,
    pub files: Vec<DiffFile>,
    /// Untracked files past [`MAX_UNTRACKED_FILES`] that this diff does not
    /// describe. Non-zero means the panel must say so rather than imply the
    /// list is complete.
    pub untracked_elided: usize,
}

impl Diff {
    /// Total (adds, dels) across all files, for the panel header.
    pub fn totals(&self) -> (usize, usize) {
        self.files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.adds, d + f.dels))
    }
}

/// One row of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeListEntry {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
}

/// Markers around the harness's block in `.git/info/exclude`, so repeated
/// calls replace their own entries instead of appending forever, and a human
/// reading the file knows what put them there.
const BLOCK_START: &str = "# >>> openOrchestra (harness-managed; safe to delete) >>>";
const BLOCK_END: &str = "# <<< openOrchestra <<<";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// Could not start `git` (binary missing, etc.).
    Spawn(String),
    /// A filesystem error while reading or writing git metadata.
    Io(String),
    /// `git` ran but exited non-zero.
    Failed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::Spawn(msg) => write!(f, "could not run git: {msg}"),
            GitError::Io(msg) => write!(f, "git metadata io error: {msg}"),
            GitError::Failed {
                command,
                code,
                stderr,
            } => write!(
                f,
                "git {command} failed ({}): {}",
                os_compat::process::exit_text(*code),
                stderr.trim()
            ),
        }
    }
}

impl std::error::Error for GitError {}

/// Git worktree manager over an injectable [`CommandRunner`].
pub struct GitWorktrees<R: CommandRunner> {
    runner: R,
    git: String,
}

impl<R: CommandRunner> GitWorktrees<R> {
    pub fn new(runner: R) -> Self {
        GitWorktrees {
            runner,
            git: "git".to_string(),
        }
    }

    pub fn runner(&self) -> &R {
        &self.runner
    }

    /// Run git in `cwd`, returning `Ok` only on exit 0.
    fn git_ok(&self, cwd: &Path, args: &[&str]) -> Result<CommandOutput, GitError> {
        let out = self
            .runner
            .run(Some(cwd), &self.git, args)
            .map_err(|e| GitError::Spawn(e.to_string()))?;
        if out.success() {
            Ok(out)
        } else {
            Err(GitError::Failed {
                command: args.join(" "),
                code: out.status,
                stderr: out.stderr,
            })
        }
    }

    /// [`git_ok`](Self::git_ok) for the read-only queries the app runs on its
    /// own, constantly and without the user asking: status, diff, rev-parse
    /// and friends.
    ///
    /// Several git config keys run arbitrary commands, and a repository's
    /// `.git/config` is not something a user audits — it can arrive inside an
    /// archive, a submodule, or be written by an agent into the shared git dir.
    /// So the background queries switch off every config-driven executable
    /// they could reach: the fsmonitor hook (`status`/`diff` call it), hooks,
    /// the pager, external diff drivers and textconv filters (added per call,
    /// on `diff` only). `--no-optional-locks` also keeps a background `status`
    /// from taking `index.lock` while the user is committing.
    ///
    /// Commands the user triggers (`worktree add`, `push`) deliberately keep
    /// the user's own hooks and filters: git-lfs, pre-push checks and the like
    /// are configuration the user chose and expects to run.
    fn git_ro(&self, cwd: &Path, args: &[&str]) -> Result<CommandOutput, GitError> {
        let mut full: Vec<&str> = READ_ONLY_HARDENING.to_vec();
        full.extend_from_slice(args);
        self.git_ok(cwd, &full)
    }

    // ---- lifecycle (§6.1) ------------------------------------------------

    /// `git worktree add -b <branch> -- <path> [<base_ref>]` from `repo_root`.
    pub fn add_worktree(
        &self,
        repo_root: &Path,
        path: &Path,
        branch: &str,
        base_ref: Option<&str>,
    ) -> Result<(), GitError> {
        let path_str = path.to_string_lossy();
        // `--` keeps caller-influenced positionals from ever parsing as flags.
        // `--no-track`: the base is a remote-tracking ref (`origin/<default>`),
        // and git's default `branch.autoSetupMerge` would make the new branch
        // track *it* — leaving every task branch claiming `origin/master` as
        // its upstream. See `push_state` for what that breaks.
        let mut args = vec![
            "worktree",
            "add",
            "--no-track",
            "-b",
            branch,
            "--",
            &path_str,
        ];
        if let Some(base) = base_ref {
            args.push(base);
        }
        self.git_ok(repo_root, &args).map(|_| ())
    }

    /// `git worktree add -- <path> <branch>`: check an existing local branch
    /// out at `path` (the Restore flow). Never creates or resets the branch.
    pub fn add_existing_worktree(
        &self,
        repo_root: &Path,
        path: &Path,
        branch: &str,
    ) -> Result<(), GitError> {
        let path_str = path.to_string_lossy();
        self.git_ok(repo_root, &["worktree", "add", "--", &path_str, branch])
            .map(|_| ())
    }

    /// `git fetch origin -- +refs/heads/<branch>:refs/remotes/origin/<branch>`
    /// then `git worktree add --no-track -b <branch> -- <path>
    /// refs/remotes/origin/<branch>`: re-create a branch that only exists on
    /// origin (the Restore flow). The explicit destination updates the
    /// remote-tracking ref even when `remote.origin.fetch` doesn't cover the
    /// branch (a single-branch clone), so the worktree never starts from a
    /// stale `origin/<branch>`.
    pub fn add_worktree_from_remote(
        &self,
        repo_root: &Path,
        path: &Path,
        branch: &str,
    ) -> Result<(), GitError> {
        let path_str = path.to_string_lossy();
        let remote_ref = format!("refs/remotes/origin/{branch}");
        let refspec = format!("+refs/heads/{branch}:{remote_ref}");
        self.git_ok(repo_root, &["fetch", "origin", "--", &refspec])?;
        self.git_ok(
            repo_root,
            &[
                "worktree",
                "add",
                "--no-track",
                "-b",
                branch,
                "--",
                &path_str,
                &remote_ref,
            ],
        )
        .map(|_| ())
    }

    /// Whether origin has `branch`: `Ok(false)` when origin is absent or
    /// answers that no such branch exists, `Err` when it could not be asked
    /// (offline, auth, locked repo) so callers never mistake that for "gone".
    pub fn remote_has_branch(&self, repo_root: &Path, branch: &str) -> Result<bool, GitError> {
        if self
            .git_ro(repo_root, &["config", "--get", "remote.origin.url"])
            .is_err()
        {
            return Ok(false);
        }
        match self.git_ro(
            repo_root,
            &["ls-remote", "--exit-code", "--heads", "origin", "--", branch],
        ) {
            Ok(_) => Ok(true),
            // `--exit-code`: 2 means "reachable, no matching ref".
            Err(GitError::Failed { code: Some(2), .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether `refs/heads/<branch>` exists in this repo.
    pub fn local_branch_exists(&self, repo_root: &Path, branch: &str) -> bool {
        let full = format!("refs/heads/{branch}");
        self.git_ro(repo_root, &["rev-parse", "--verify", "--quiet", &full])
            .is_ok()
    }

    /// `git worktree remove --force <path>` — removes the worktree dir, leaving
    /// the branch intact (the Archive flow keeps the branch; Delete follows up
    /// with [`delete_branch`]).
    ///
    /// [`delete_branch`]: GitWorktrees::delete_branch
    pub fn remove_worktree(&self, repo_root: &Path, path: &Path) -> Result<(), GitError> {
        let path_str = path.to_string_lossy();
        self.git_ok(
            repo_root,
            &["worktree", "remove", "--force", "--", &path_str],
        )
        .map(|_| ())
    }

    /// `git branch -D <branch>` (Delete flow only — §6.1 D6).
    pub fn delete_branch(&self, repo_root: &Path, branch: &str) -> Result<(), GitError> {
        self.git_ok(repo_root, &["branch", "-D", "--", branch])
            .map(|_| ())
    }

    /// Parse `git worktree list --porcelain`.
    pub fn list_worktrees(&self, repo_root: &Path) -> Result<Vec<WorktreeListEntry>, GitError> {
        let out = self.git_ro(repo_root, &["worktree", "list", "--porcelain"])?;
        Ok(parse_worktree_list(&out.stdout))
    }

    // ---- status / diff ---------------------------------------------------

    /// The main checkout root for a directory (`git rev-parse --show-toplevel`).
    pub fn repo_root(&self, dir: &Path) -> Result<std::path::PathBuf, GitError> {
        let out = self.git_ro(dir, &["rev-parse", "--show-toplevel"])?;
        Ok(std::path::PathBuf::from(out.stdout.trim()))
    }

    /// Add `patterns` to the repo's local exclude file, so harness-written
    /// files never show up as changes in the user's project.
    ///
    /// Uses `.git/info/exclude` rather than the repo's tracked `.gitignore`:
    /// the harness must not edit a file the user commits. Entries are wrapped
    /// in a marked block shared by all the adapters in this repo.
    ///
    /// **The path is the git *common* dir, not the worktree's git dir.**
    /// Verified against real git: writing to a linked worktree's own
    /// `$GIT_DIR/info/exclude` has **no effect** — git only reads
    /// `$GIT_COMMON_DIR/info/exclude`. One consequence worth knowing: the
    /// exclusions apply to the main checkout and every worktree of that repo,
    /// which is what we want (one entry covers every worktree the harness will
    /// ever create there).
    pub fn exclude_locally(&self, dir: &Path, patterns: &[&str]) -> Result<(), GitError> {
        if patterns.is_empty() {
            return Ok(());
        }
        let common = self.git_ro(dir, &["rev-parse", "--git-common-dir"])?;
        let common = common.stdout.trim();
        // `--git-common-dir` may be relative to `dir` (it is plain `.git` for a
        // primary checkout), so resolve it against the directory we asked in.
        let common = if Path::new(common).is_absolute() {
            std::path::PathBuf::from(common)
        } else {
            dir.join(common)
        };

        let info = common.join("info");
        let exclude = info.join("exclude");
        let io_error = |err: std::io::Error| GitError::Io(err.to_string());
        std::fs::create_dir_all(&info).map_err(io_error)?;
        // The exclude file itself is replaced on each write. Lock a stable
        // sibling across both threads and app instances.
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(info.join(".exclude.harness.lock"))
            .map_err(io_error)?;
        lock.lock().map_err(io_error)?;
        let existing = match std::fs::read_to_string(&exclude) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(io_error(err)),
        };

        let mut kept: Vec<&str> = Vec::new();
        let mut managed = Vec::new();
        let mut inside = false;
        for line in existing.lines() {
            if line == BLOCK_START {
                inside = true;
                continue;
            }
            if line == BLOCK_END {
                inside = false;
                continue;
            }
            if inside {
                managed.push(line);
            } else {
                kept.push(line);
            }
        }

        let mut out = kept.join("\n");
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(BLOCK_START);
        out.push('\n');
        let mut seen = std::collections::HashSet::new();
        for pattern in managed.into_iter().chain(patterns.iter().copied()) {
            if seen.insert(pattern) {
                out.push_str(pattern);
                out.push('\n');
            }
        }
        out.push_str(BLOCK_END);
        out.push('\n');

        if out == existing {
            return Ok(());
        }
        // Atomic, like every other write in this codebase: git may be reading
        // this file concurrently, and a truncated exclude file would start
        // showing spurious changes.
        let tmp = info.join(".exclude.harness.tmp");
        std::fs::write(&tmp, out).map_err(|e| GitError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &exclude).map_err(|e| GitError::Io(e.to_string()))?;
        Ok(())
    }

    /// Whether a ref resolves in this repo (e.g. to prefer `origin/main` over a
    /// local `main` for the diff base).
    pub fn ref_exists(&self, dir: &Path, git_ref: &str) -> bool {
        is_safe_ref(git_ref)
            && self
                .git_ro(dir, &["rev-parse", "--verify", "--quiet", git_ref])
                .is_ok()
    }

    /// Default branch name, from `origin/HEAD` when present, else a local
    /// `main`/`master` probe.
    pub fn default_branch(&self, repo_root: &Path) -> Result<String, GitError> {
        if let Ok(out) = self.git_ro(
            repo_root,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        ) {
            let name = out.stdout.trim();
            if let Some(stripped) = name.strip_prefix("origin/") {
                return Ok(stripped.to_string());
            }
            if !name.is_empty() {
                return Ok(name.to_string());
            }
        }
        for candidate in ["main", "master"] {
            if self
                .git_ok(repo_root, &["rev-parse", "--verify", "--quiet", candidate])
                .is_ok()
            {
                return Ok(candidate.to_string());
            }
        }
        // Last resort: the current branch of the repo root.
        let out = self.git_ro(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        Ok(out.stdout.trim().to_string())
    }

    /// The branch currently checked out in `dir`, even before its first commit.
    /// Returns `HEAD` for a detached checkout.
    pub fn current_branch(&self, dir: &Path) -> Result<String, GitError> {
        if let Some(branch) = self
            .git_ro(dir, &["symbolic-ref", "--quiet", "HEAD"])
            .ok()
            .and_then(|out| {
                out.stdout
                    .trim()
                    .strip_prefix("refs/heads/")
                    .map(str::to_owned)
            })
        {
            return Ok(branch);
        }
        let out = self.git_ro(dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        Ok(out.stdout.trim().to_string())
    }

    /// Dirty-file count + ahead/behind. `upstream` is the ref to compare
    /// against (e.g. `origin/main` or `@{upstream}`); when it cannot be
    /// resolved, ahead/behind are reported as 0 rather than erroring.
    pub fn status(&self, worktree: &Path, upstream: Option<&str>) -> Result<GitStatus, GitError> {
        let porcelain = self.git_ro(worktree, &["status", "--porcelain"])?;
        let dirty_files = porcelain.stdout.lines().filter(|l| !l.is_empty()).count();

        let (mut ahead, mut behind) = (0, 0);
        if let Some(upstream) = upstream.filter(|u| is_safe_ref(u)) {
            let range = format!("{upstream}...HEAD");
            if let Ok(out) = self.git_ro(worktree, &["rev-list", "--left-right", "--count", &range])
            {
                // "<behind>\t<ahead>" — left = upstream-only, right = HEAD-only.
                let mut nums = out.stdout.split_whitespace();
                behind = nums.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                ahead = nums.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            }
        }

        Ok(GitStatus {
            dirty_files,
            ahead,
            behind,
        })
    }

    /// Where this branch stands against its **own** tracking branch.
    ///
    /// Deliberately not [`GitStatus::ahead`], which counts against the repo's
    /// default branch: a worktree on `feat/x` is legitimately 3 ahead of
    /// `origin/main` while being fully pushed to `origin/feat/x`, and a push
    /// button driven by that number would offer to push nothing. Only
    /// `@{upstream}` answers "is this work on the remote yet".
    ///
    /// With no upstream — a branch created here and never published — the count
    /// falls back to commits not on `fallback` (the repo's `origin/<default>`),
    /// which is exactly what publishing would send.
    pub fn push_state(&self, worktree: &Path, fallback: &str) -> PushState {
        let upstream = self
            .git_ok(
                worktree,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ],
            )
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|s| !s.is_empty());

        // An upstream only counts as *published* when it is this branch's own
        // name on the remote. A worktree branched off `origin/<default>`
        // inherits that branch as its upstream — git's `branch.autoSetupMerge`
        // default — so `feat/x` comes into the world tracking `origin/master`.
        // Treating that as published makes the caller send a bare `git push`,
        // which under `push.default = simple` fails with "the upstream branch
        // of your current branch does not match the name of your current
        // branch", and under `upstream`/`matching` would quietly land the
        // task's commits on the default branch. Reporting `None` routes it to
        // the publish path instead, which sets the upstream correctly.
        //
        // `branch.<b>.merge` is the exact test. Comparing the abbreviated names
        // would call a branch `x` tracking `origin/feat/x` a match.
        let upstream = upstream.filter(|_| {
            let Ok(branch) = self.current_branch(worktree) else {
                return false;
            };
            self.git_ro(
                worktree,
                &["config", "--get", &format!("branch.{branch}.merge")],
            )
            .is_ok_and(|o| upstream_is_own_branch(o.stdout.trim(), &branch))
        });

        let base = upstream.clone().unwrap_or_else(|| fallback.to_string());
        let range = format!("{base}..HEAD");
        let unpushed = self
            .git_ok(worktree, &["rev-list", "--count", &range])
            .ok()
            .and_then(|o| o.stdout.trim().parse().ok())
            .unwrap_or(0);

        PushState { upstream, unpushed }
    }

    /// The remote a never-published branch should be published to: `origin` when
    /// it exists, else the first remote configured. `None` means the repo has no
    /// remote at all, and the caller must not offer to publish.
    pub fn default_remote(&self, worktree: &Path) -> Option<String> {
        let out = self.git_ro(worktree, &["remote"]).ok()?;
        let names: Vec<&str> = out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| is_safe_ref(l))
            .collect();
        names
            .iter()
            .find(|n| **n == "origin")
            .or_else(|| names.first())
            .map(|n| n.to_string())
    }

    /// `git push`, or `git push -u <remote> <branch>` when `publish_to` names a
    /// remote — the first publication of a branch has to say where it goes and
    /// record the upstream, or the next push asks the same question again.
    ///
    /// Returns git's stderr, which is where it writes the human-readable result
    /// ("Everything up-to-date", the new-branch hint, the rejection reason), so
    /// the caller can show what actually happened rather than a bare success.
    pub fn push(
        &self,
        worktree: &Path,
        publish_to: Option<(&str, &str)>,
    ) -> Result<String, GitError> {
        let out = match publish_to {
            // Fully-qualified refspec rather than a bare branch name: `git push
            // -u <remote> <branch>` still consults `push.default`, and on a
            // branch that inherited someone else's upstream that is how commits
            // end up on the wrong remote branch. `HEAD:refs/heads/<branch>` can
            // only ever mean this branch, there.
            Some((remote, branch)) => {
                let refspec = format!("HEAD:refs/heads/{branch}");
                // `--` and the dash check together: a remote named like an
                // option (`--receive-pack=<cmd>`) can be hand-written into
                // `.git/config`, and would otherwise reach git as a flag.
                if !is_safe_ref(remote) {
                    // Git never ran, so there is no exit status to report.
                    return Err(GitError::Spawn(format!(
                        "refusing to push to a remote named {remote:?}"
                    )));
                }
                self.git_ok(worktree, &["push", "-u", "--", remote, &refspec])?
            }
            None => self.git_ok(worktree, &["push"])?,
        };
        Ok(out.stderr.trim().to_string())
    }

    /// Refuse a name that git would read as an option; git never ran.
    fn safe_ref<'a>(&self, r: &'a str, what: &str) -> Result<&'a str, GitError> {
        if is_safe_ref(r) {
            Ok(r)
        } else {
            Err(GitError::Spawn(format!(
                "refusing to use {what} named {r:?}"
            )))
        }
    }

    /// Whether `ancestor` is an ancestor of, or equal to, `descendant`.
    pub fn is_ancestor(
        &self,
        dir: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, GitError> {
        self.safe_ref(ancestor, "a commit")?;
        self.safe_ref(descendant, "a commit")?;
        match self.git_ro(dir, &["merge-base", "--is-ancestor", ancestor, descendant]) {
            Ok(_) => Ok(true),
            Err(GitError::Failed { code: Some(1), .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Create `new` at `from` and switch to it. An existing `new` is accepted
    /// only when it already contains `from`'s head (it is then switched to,
    /// untouched); otherwise the worktree stays where it is.
    pub fn branch_from(&self, dir: &Path, new: &str, from: &str) -> Result<(), GitError> {
        self.safe_ref(new, "a branch")?;
        self.safe_ref(from, "a base")?;
        let full = format!("refs/heads/{new}");
        let exists = self
            .git_ro(dir, &["rev-parse", "--verify", "--quiet", &full])
            .is_ok();
        if !exists {
            self.git_ok(dir, &["switch", "-c", new, from])?;
            return Ok(());
        }
        if !self.is_ancestor(dir, from, &full)? {
            return Err(GitError::Failed {
                command: format!("switch {new}"),
                code: Some(1),
                stderr: format!(
                    "branch \u{2018}{new}\u{2019} already exists and is not based on \u{2018}{from}\u{2019}"
                ),
            });
        }
        self.git_ok(dir, &["switch", new])?;
        Ok(())
    }

    /// Switch the worktree to the existing branch `branch`.
    pub fn switch(&self, dir: &Path, branch: &str) -> Result<(), GitError> {
        self.safe_ref(branch, "a branch")?;
        self.git_ok(dir, &["switch", branch])?;
        Ok(())
    }

    /// Fast-forward local branch `branch` to the commit `to` names, when
    /// the branch's tip is a strict ancestor of it (`to` only adds commits;
    /// nothing is rewritten): `merge --ff-only` while `dir` has the branch
    /// checked out, else `update-ref` from the tip it checked (so a commit
    /// that landed on the branch since is never overwritten). A branch
    /// another worktree has checked out, or is rebasing, is refused.
    /// Whether it moved;
    /// `false`, touching nothing, when the branch or `to` is not here, the
    /// branch is at `to` already, or it has commits `to` lacks (ahead or
    /// diverged).
    pub fn fast_forward(&self, dir: &Path, branch: &str, to: &str) -> Result<bool, GitError> {
        self.safe_ref(branch, "a branch")?;
        self.safe_ref(to, "a commit")?;
        let tip = self.commit_of(dir, &format!("refs/heads/{branch}"));
        let (Some(tip), Some(target)) = (tip, self.commit_of(dir, to)) else {
            return Ok(false);
        };
        if tip == target || !self.is_ancestor(dir, &tip, &target)? {
            return Ok(false);
        }
        if self.current_branch(dir)? == branch {
            self.git_ok(dir, &["merge", "--ff-only", "--quiet", &target])?;
            return Ok(true);
        }
        let elsewhere = self
            .list_worktrees(dir)?
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(branch) || self.rebasing(w, branch));
        if let Some(w) = elsewhere {
            return Err(GitError::Failed {
                command: format!("update-ref refs/heads/{branch}"),
                code: None,
                stderr: format!(
                    "branch \u{2018}{branch}\u{2019} is checked out in another worktree, at {}",
                    w.path
                ),
            });
        }
        let full = format!("refs/heads/{branch}");
        self.git_ok(dir, &["update-ref", &full, &target, &tip])?;
        Ok(true)
    }

    /// Whether worktree `w` is detached in the middle of a rebase of
    /// `branch`: its git dir's `rebase-merge/head-name` or
    /// `rebase-apply/head-name` names it. `git worktree list` shows such a
    /// worktree as detached, though the branch is in use there.
    fn rebasing(&self, w: &WorktreeListEntry, branch: &str) -> bool {
        if w.branch.is_some() {
            return false;
        }
        let Ok(out) = self.git_ro(Path::new(&w.path), &["rev-parse", "--absolute-git-dir"]) else {
            return false;
        };
        let git_dir = std::path::PathBuf::from(out.stdout.trim());
        let full = format!("refs/heads/{branch}");
        ["rebase-merge", "rebase-apply"].iter().any(|d| {
            std::fs::read_to_string(git_dir.join(d).join("head-name"))
                .is_ok_and(|name| name.trim() == full)
        })
    }

    /// Whether the worktree has nothing to commit; untracked files count.
    pub fn is_clean(&self, dir: &Path) -> Result<bool, GitError> {
        let out = self.git_ro(dir, &["status", "--porcelain"])?;
        Ok(out.stdout.trim().is_empty())
    }

    /// The commit `rev` names (`rev-parse --verify <rev>^{commit}`), or
    /// `None` when it names none here.
    pub fn commit_of(&self, dir: &Path, rev: &str) -> Option<String> {
        if !is_safe_ref(rev) {
            return None;
        }
        let out = self
            .git_ro(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{rev}^{{commit}}"),
                ],
            )
            .ok()?;
        let sha = out.stdout.trim();
        (!sha.is_empty()).then(|| sha.to_string())
    }

    /// The commits of `head` with no patch-equivalent commit in `upstream`
    /// (the `+` lines of `git cherry <upstream> <head> [<limit>]`), oldest
    /// first; with `limit`, only those after it.
    pub fn cherry(
        &self,
        dir: &Path,
        upstream: &str,
        head: &str,
        limit: Option<&str>,
    ) -> Result<Vec<String>, GitError> {
        self.safe_ref(upstream, "a commit")?;
        self.safe_ref(head, "a commit")?;
        let mut args = vec!["cherry", upstream, head];
        if let Some(limit) = limit {
            args.push(self.safe_ref(limit, "a commit")?);
        }
        let out = self.git_ro(dir, &args)?;
        Ok(out
            .stdout
            .lines()
            .filter_map(|l| l.strip_prefix("+ "))
            .map(|sha| sha.trim().to_string())
            .collect())
    }

    /// How many of a branch's newest reflog entries
    /// [`reflog_holds`](Self::reflog_holds) looks through.
    const REFLOG_LOOKBACK: usize = 100;

    /// Whether local branch `branch` once held `commit`: it is an ancestor
    /// of, or equal to, one of the branch's newest reflog entries
    /// ([`Self::REFLOG_LOOKBACK`]). So the work in `commit` was the
    /// branch's own, even if a rebase rewrote it since.
    pub fn reflog_holds(&self, dir: &Path, branch: &str, commit: &str) -> Result<bool, GitError> {
        self.safe_ref(commit, "a commit")?;
        let entries = self.reflog_entries(dir, branch)?;
        if entries.iter().any(|e| e == commit) {
            return Ok(true);
        }
        for entry in entries {
            if self.is_ancestor(dir, commit, &entry)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether local branch `branch` was once at `commit` itself: it is one
    /// of the branch's newest reflog entries ([`Self::REFLOG_LOOKBACK`]), not
    /// only under one as [`reflog_holds`](Self::reflog_holds) allows.
    pub fn reflog_has_entry(
        &self,
        dir: &Path,
        branch: &str,
        commit: &str,
    ) -> Result<bool, GitError> {
        self.safe_ref(commit, "a commit")?;
        Ok(self
            .reflog_entries(dir, branch)?
            .iter()
            .any(|e| e == commit))
    }

    /// The commits of local branch `branch`'s newest reflog entries
    /// ([`Self::REFLOG_LOOKBACK`]), newest first, runs of one commit as one.
    fn reflog_entries(&self, dir: &Path, branch: &str) -> Result<Vec<String>, GitError> {
        self.safe_ref(branch, "a branch")?;
        let limit = format!("-{}", Self::REFLOG_LOOKBACK);
        let out = self.git_ro(
            dir,
            &[
                "log",
                "-g",
                "--format=%H",
                &limit,
                &format!("refs/heads/{branch}"),
            ],
        )?;
        let mut entries: Vec<String> = out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        entries.dedup();
        Ok(entries)
    }

    /// Where the history of `head` left local branch `branch`, by the
    /// branch's reflog (`git merge-base --fork-point refs/heads/<branch>
    /// <head>`): the newest commit the branch once held that `head` is built
    /// on, even after the branch was rewritten. `None` when the branch is not
    /// here or `head` was never built on it.
    pub fn fork_point(
        &self,
        dir: &Path,
        branch: &str,
        head: &str,
    ) -> Result<Option<String>, GitError> {
        self.safe_ref(branch, "a branch")?;
        self.safe_ref(head, "a commit")?;
        let full = format!("refs/heads/{branch}");
        if !self.ref_exists(dir, &full) {
            return Ok(None);
        }
        match self.git_ro(dir, &["merge-base", "--fork-point", &full, head]) {
            Ok(out) => Ok(Some(out.stdout.trim().to_string()).filter(|s| !s.is_empty())),
            Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether `to` holds a merge commit that `from` does not (`git rev-list
    /// --merges <from>..<to>`).
    pub fn has_merge_between(&self, dir: &Path, from: &str, to: &str) -> Result<bool, GitError> {
        self.safe_ref(from, "a commit")?;
        self.safe_ref(to, "a commit")?;
        let range = format!("{from}..{to}");
        let out = self.git_ro(dir, &["rev-list", "--merges", "--max-count=1", &range])?;
        Ok(!out.stdout.trim().is_empty())
    }

    /// Replay the current branch onto `onto`. On conflicts, the files with
    /// unmerged entries are collected, the rebase is aborted, and they are
    /// returned; any other failure is an error.
    pub fn rebase_onto(&self, dir: &Path, onto: &str) -> Result<RebaseOutcome, GitError> {
        self.safe_ref(onto, "a base")?;
        if self.is_ancestor(dir, onto, "HEAD")? {
            return Ok(RebaseOutcome::UpToDate);
        }
        self.rebase_aborting_conflicts(dir, &["rebase", onto])
    }

    /// Replay onto `onto` only the current branch's commits that are not in
    /// `upstream` (`git rebase --onto <onto> <upstream>`): after the branch
    /// below was squash-merged, `upstream` is its old head, so its own
    /// commits are not replayed again. Up to date when `onto` is in the
    /// branch already. Conflicts as [`rebase_onto`](Self::rebase_onto)'s.
    pub fn rebase_onto_from(
        &self,
        dir: &Path,
        onto: &str,
        upstream: &str,
    ) -> Result<RebaseOutcome, GitError> {
        self.safe_ref(onto, "a base")?;
        self.safe_ref(upstream, "a commit")?;
        if self.is_ancestor(dir, onto, "HEAD")? {
            return Ok(RebaseOutcome::UpToDate);
        }
        self.rebase_aborting_conflicts(dir, &["rebase", "--onto", onto, upstream])
    }

    /// [`rebase_onto`](Self::rebase_onto) (`upstream` `None`) or
    /// [`rebase_onto_from`](Self::rebase_onto_from) (`Some`), except that a
    /// replay stopped on conflicts is left stopped: the conflicting files
    /// stay in place, the rebase in progress, for someone to resolve and
    /// `git rebase --continue`. Any other failure is aborted and an error,
    /// as theirs are.
    pub fn rebase_onto_keep_conflict(
        &self,
        dir: &Path,
        onto: &str,
        upstream: Option<&str>,
    ) -> Result<RebaseOutcome, GitError> {
        self.safe_ref(onto, "a base")?;
        if let Some(upstream) = upstream {
            self.safe_ref(upstream, "a commit")?;
        }
        if self.is_ancestor(dir, onto, "HEAD")? {
            return Ok(RebaseOutcome::UpToDate);
        }
        let args = match upstream {
            Some(upstream) => vec!["rebase", "--onto", onto, upstream],
            None => vec!["rebase", onto],
        };
        match self.git_ok(dir, &args) {
            Ok(_) => Ok(RebaseOutcome::Rebased),
            Err(e) => {
                let files = self.unmerged_files(dir);
                if files.is_empty() {
                    // Nothing to abort when the rebase never started.
                    let _ = self.git_ok(dir, &["rebase", "--abort"]);
                    return Err(e);
                }
                Ok(RebaseOutcome::Conflict { files })
            }
        }
    }

    /// Whether a rebase is in progress in the worktree at `dir`: its own
    /// git dir (a linked worktree's, not the repository's) holds
    /// `rebase-merge` or `rebase-apply`.
    pub fn rebase_in_progress(&self, dir: &Path) -> Result<bool, GitError> {
        let git_dir = self.own_git_dir(dir)?;
        Ok(["rebase-merge", "rebase-apply"]
            .iter()
            .any(|d| git_dir.join(d).exists()))
    }

    /// The branch the rebase in progress in the worktree at `dir` is
    /// replaying (its `head-name`, `refs/heads/<branch>`), or `None` when
    /// none is, or it replays a detached HEAD.
    pub fn rebase_head_name(&self, dir: &Path) -> Result<Option<String>, GitError> {
        let git_dir = self.own_git_dir(dir)?;
        Ok(["rebase-merge", "rebase-apply"].iter().find_map(|d| {
            std::fs::read_to_string(git_dir.join(d).join("head-name"))
                .ok()
                .map(|name| name.trim().to_string())
                .filter(|name| name.starts_with("refs/heads/"))
        }))
    }

    /// The worktree's own git dir (`rev-parse --absolute-git-dir`): a linked
    /// worktree's, not the repository's.
    fn own_git_dir(&self, dir: &Path) -> Result<std::path::PathBuf, GitError> {
        let out = self.git_ro(dir, &["rev-parse", "--absolute-git-dir"])?;
        Ok(std::path::PathBuf::from(out.stdout.trim()))
    }

    /// Abort the rebase in progress in the worktree at `dir`, if there is
    /// one (`git rebase --abort`): the branch goes back to where the rebase
    /// started. Whether there was one.
    pub fn abort_rebase(&self, dir: &Path) -> Result<bool, GitError> {
        if !self.rebase_in_progress(dir)? {
            return Ok(false);
        }
        self.git_ok(dir, &["rebase", "--abort"])?;
        Ok(true)
    }

    /// The files with unmerged entries (`git diff --name-only
    /// --diff-filter=U`); none when git cannot tell.
    fn unmerged_files(&self, dir: &Path) -> Vec<String> {
        self.git_ro(dir, &["diff", "--name-only", "--diff-filter=U"])
            .map(|o| {
                o.stdout
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Run the rebase `args`; on conflicts, collect the unmerged files,
    /// abort it and return them.
    fn rebase_aborting_conflicts(
        &self,
        dir: &Path,
        args: &[&str],
    ) -> Result<RebaseOutcome, GitError> {
        match self.git_ok(dir, args) {
            Ok(_) => Ok(RebaseOutcome::Rebased),
            Err(e) => {
                let files = self.unmerged_files(dir);
                // Nothing to abort when the rebase never started (a dirty
                // tree, say); the original error is what matters then.
                let aborted = self.git_ok(dir, &["rebase", "--abort"]);
                if files.is_empty() {
                    return Err(e);
                }
                aborted?;
                Ok(RebaseOutcome::Conflict { files })
            }
        }
    }

    /// `git push --force-with-lease=refs/heads/<branch>:<expected> --
    /// <remote> <branch>`: the push goes through only while the remote's
    /// branch is still at `expected`, the commit the caller examined. Not a
    /// bare lease, which trusts the remote-tracking ref: every worktree of
    /// the repository shares it, and any fetch (another task's, an IDE's)
    /// moves it to commits the caller never saw. Only the app calls this,
    /// and only for factory item branches.
    pub fn push_force_with_lease(
        &self,
        dir: &Path,
        remote: &str,
        branch: &str,
        expected: &str,
    ) -> Result<(), GitError> {
        self.safe_ref(remote, "a remote")?;
        self.safe_ref(branch, "a branch")?;
        if expected.is_empty() || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(GitError::Spawn(format!(
                "refusing to lease on a commit named {expected:?}"
            )));
        }
        let lease = format!("--force-with-lease=refs/heads/{branch}:{expected}");
        let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        self.git_ok(dir, &["push", &lease, "--", remote, &refspec])?;
        Ok(())
    }

    /// `git fetch -- <remote>`.
    pub fn fetch(&self, dir: &Path, remote: &str) -> Result<(), GitError> {
        self.safe_ref(remote, "a remote")?;
        self.git_ok(dir, &["fetch", "--", remote])?;
        Ok(())
    }

    /// Diff the worktree against `merge-base(base_ref, HEAD)` (§6.1 D10).
    ///
    /// **Summary only** — per-file numstat + name-status, no bodies. Reading
    /// the full unified text here is what made a large branch expensive: a
    /// changeset of tens of thousands of lines was fetched, held in memory, and
    /// re-split per file, all to draw the one file on screen. Bodies come from
    /// [`file_diff`](Self::file_diff), one file at a time, when the viewer asks.
    ///
    /// If the merge base cannot be resolved, returns an empty diff (not an
    /// error).
    pub fn diff(&self, worktree: &Path, base_ref: &str) -> Result<Diff, GitError> {
        if !is_safe_ref(base_ref) {
            return Ok(Diff::default());
        }
        let base = match self.git_ro(worktree, &["merge-base", base_ref, "HEAD"]) {
            Ok(out) => out.stdout.trim().to_string(),
            Err(_) => return Ok(Diff::default()),
        };
        if base.is_empty() {
            return Ok(Diff::default());
        }

        let numstat = self.git_ro(
            worktree,
            &["diff", "--no-ext-diff", "--no-textconv", "--numstat", &base],
        )?;
        let name_status = self.git_ro(
            worktree,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--name-status",
                &base,
            ],
        )?;

        let files = merge_diff(&numstat.stdout, &name_status.stdout);
        Ok(Diff {
            base,
            files,
            untracked_elided: 0,
        })
    }

    /// One file's unified diff, fetched on demand.
    ///
    /// `base` is the *resolved* merge-base from [`Diff::base`], not a ref: the
    /// range was already pinned when the summary was computed, and re-resolving
    /// it here would let a commit landing mid-review silently move the goalposts
    /// between the file list and the body beside it.
    ///
    /// An untracked file has no `base` side at all, so it goes through
    /// `--no-index` against `/dev/null`, which exits 1 to mean "these differ" —
    /// the expected outcome — and so cannot go through `git_ok`.
    ///
    /// `renamed_from` names the file's path at the base, and must be passed for
    /// a renamed file or the diff comes back as a whole-file addition.
    pub fn file_diff(
        &self,
        worktree: &Path,
        base: &str,
        path: &str,
        untracked: bool,
        renamed_from: Option<&str>,
    ) -> String {
        if untracked {
            return self
                .runner
                .run(
                    Some(worktree),
                    &self.git,
                    &[
                        "--no-optional-locks",
                        "-c",
                        "core.fsmonitor=false",
                        "-c",
                        "core.pager=cat",
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-index",
                        "--",
                        "/dev/null",
                        path,
                    ],
                )
                .map(|o| o.stdout)
                .unwrap_or_default();
        }
        if base.is_empty() {
            return String::new();
        }
        // Both ends named, so rename detection has a pair to work with; git
        // needs `--find-renames` explicitly once the pathspec is narrowed.
        if !is_safe_ref(base) {
            return String::new();
        }
        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", base];
        if renamed_from.is_some() {
            args.push("--find-renames");
        }
        args.push("--");
        if let Some(old) = renamed_from {
            args.push(old);
        }
        args.push(path);
        self.git_ro(worktree, &args)
            .map(|o| o.stdout)
            .unwrap_or_default()
    }

    /// The bytes of `path` as it is at `rev`, for showing a binary file (an
    /// image) as it was before the change. `None` when `rev` could be read
    /// as an option, the file does not exist there, or it is larger than
    /// [`MAX_FILE_BYTES`] (checked before reading it).
    pub fn file_bytes_at(&self, worktree: &Path, rev: &str, path: &str) -> Option<Vec<u8>> {
        self.file_bytes_capped(worktree, rev, path, MAX_FILE_BYTES)
    }

    fn file_bytes_capped(
        &self,
        worktree: &Path,
        rev: &str,
        path: &str,
        cap: u64,
    ) -> Option<Vec<u8>> {
        if !is_safe_ref(rev) || path.is_empty() {
            return None;
        }
        let object = format!("{rev}:{path}");
        let size: u64 = self
            .git_ro(worktree, &["cat-file", "-s", &object])
            .ok()?
            .stdout
            .trim()
            .parse()
            .ok()?;
        if size > cap {
            return None;
        }
        let mut args: Vec<&str> = READ_ONLY_HARDENING.to_vec();
        args.extend_from_slice(&["cat-file", "blob", &object]);
        let out = self.runner.run_bytes(Some(worktree), &self.git, &args).ok()?;
        out.success().then_some(out.stdout)
    }

    /// Paths git can see but is not tracking, with `.gitignore` respected.
    /// Sorted, so the diff's file list does not reshuffle between refreshes.
    pub fn untracked_files(&self, worktree: &Path) -> Vec<PathBuf> {
        let Ok(out) = self.git_ro(worktree, &["ls-files", "--others", "--exclude-standard"]) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        paths.sort();
        paths
    }

    /// The summary row for one untracked file: its path and how many lines it
    /// adds.
    ///
    /// Counted by reading the file rather than by shelling out to
    /// `git diff --no-index`, which is what this used to do. The output of that
    /// command was thrown away except for its line count, and a hundred
    /// untracked files meant a hundred process spawns before the panel could
    /// draw anything. The body still comes from git, via
    /// [`file_diff`](Self::file_diff), if and when the file is opened.
    ///
    /// A NUL byte in the first block means binary, git's own heuristic; binary
    /// files report zero adds, exactly as `git diff` does.
    fn untracked_summary(&self, worktree: &Path, path: &Path) -> Option<DiffFile> {
        let bytes = std::fs::read(worktree.join(path)).ok()?;
        let binary = bytes.iter().take(8000).any(|b| *b == 0);
        let adds = if binary {
            0
        } else {
            // A trailing newline terminates the last line rather than starting
            // an empty one, which is also how git counts.
            bytes.iter().filter(|b| **b == b'\n').count()
                + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))
        };
        Some(DiffFile {
            path: path.to_string_lossy().into_owned(),
            change: Change::Added,
            adds,
            dels: 0,
            untracked: true,
            renamed_from: None,
            binary,
        })
    }

    /// [`diff`](Self::diff) plus the untracked files, which `git diff` never
    /// lists.
    ///
    /// Both ends of the range are the working tree, and a file you just created
    /// is part of it — without this, the panel's default view would omit brand
    /// new files until they were staged, which is precisely when you most want
    /// to see them. The index is never touched: `git add -N` would produce this
    /// for free, but a viewer that stages your files as a side effect of being
    /// looked at is not one you can trust.
    pub fn diff_including_untracked(
        &self,
        worktree: &Path,
        base_ref: &str,
    ) -> Result<Diff, GitError> {
        let mut diff = self.diff(worktree, base_ref)?;
        let untracked = self.untracked_files(worktree);
        let shown = untracked.len().min(MAX_UNTRACKED_FILES);
        for path in &untracked[..shown] {
            if let Some(file) = self.untracked_summary(worktree, path) {
                diff.files.push(file);
            }
        }
        diff.untracked_elided = untracked.len() - shown;
        Ok(diff)
    }
}

/// The largest file [`GitWorktrees::file_bytes_at`] reads: 20 MB.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// How many untracked files a diff will describe before it stops and reports
/// the remainder. An un-ignored `node_modules` or build directory runs to
/// thousands, and each file costs its own `git diff --no-index`.
pub const MAX_UNTRACKED_FILES: usize = 100;

/// Whether a `branch.<name>.merge` value names the branch's own counterpart on
/// the remote, rather than some other branch it was created from.
fn upstream_is_own_branch(merge_ref: &str, branch: &str) -> bool {
    merge_ref == format!("refs/heads/{branch}")
}

/// Parse `git worktree list --porcelain` (records separated by blank lines).
fn parse_worktree_list(stdout: &str) -> Vec<WorktreeListEntry> {
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut head: Option<String> = None;

    let mut flush =
        |path: &mut Option<String>, branch: &mut Option<String>, head: &mut Option<String>| {
            if let Some(p) = path.take() {
                out.push(WorktreeListEntry {
                    path: p,
                    branch: branch.take(),
                    head: head.take(),
                });
            }
        };

    for line in stdout.lines() {
        if line.is_empty() {
            flush(&mut path, &mut branch, &mut head);
        } else if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(p.to_string());
        } else if let Some(b) = line.strip_prefix("branch ") {
            // "branch refs/heads/foo" -> "foo"
            branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            head = Some(h.to_string());
        }
    }
    flush(&mut path, &mut branch, &mut head);
    out
}

/// Merge `--numstat` (adds/dels) with `--name-status` (change kind), keyed by
/// path, preserving name-status order.
fn merge_diff(numstat: &str, name_status: &str) -> Vec<DiffFile> {
    // path -> (adds, dels, binary)
    let mut counts: Vec<(String, usize, usize, bool)> = Vec::new();
    for line in numstat.lines() {
        let mut cols = line.split('\t');
        let adds = cols.next();
        let dels = cols.next();
        let path = cols.next();
        if let (Some(adds), Some(dels), Some(path)) = (adds, dels, path) {
            // "-" in both columns marks a binary file; its counts are 0.
            let binary = adds == "-" && dels == "-";
            let adds = adds.parse().unwrap_or(0);
            let dels = dels.parse().unwrap_or(0);
            counts.push((numstat_new_path(path), adds, dels, binary));
        }
    }

    let mut files = Vec::new();
    for line in name_status.lines() {
        let mut cols = line.split('\t');
        let status = match cols.next() {
            Some(s) if !s.is_empty() => s,
            _ => continue,
        };
        // For renames (R100 old new) the new path is the last column, and what
        // remains before it is the old one — which a per-path body fetch needs
        // in order to see the rename at all.
        let path = match cols.next_back() {
            Some(p) => p.to_string(),
            None => continue,
        };
        let renamed_from = cols.next().map(str::to_string).filter(|p| !p.is_empty());
        let (adds, dels, binary) = counts
            .iter()
            .find(|(p, _, _, _)| *p == path)
            .map(|(_, a, d, b)| (*a, *d, *b))
            .unwrap_or((0, 0, false));
        files.push(DiffFile {
            path,
            change: Change::from_name_status(status),
            adds,
            dels,
            // Everything `git diff` itself lists is tracked by definition;
            // untracked rows are appended by `diff_including_untracked`.
            untracked: false,
            renamed_from,
            binary,
        });
    }
    files
}

/// The post-rename path of a `--numstat` path column. A rename prints as
/// `old => new`, or with the shared part outside braces as
/// `dir/{old => new}/rest`; any other path is returned as it is.
fn numstat_new_path(raw: &str) -> String {
    if let (Some(open), Some(close)) = (raw.find('{'), raw.rfind('}')) {
        if open < close {
            if let Some((_, new)) = raw[open + 1..close].split_once(" => ") {
                // `{ => b}` and `{a => }` leave a doubled slash where one side
                // is empty.
                let joined = format!("{}{}{}", &raw[..open], new, &raw[close + 1..]);
                return joined.replace("//", "/");
            }
        }
    }
    match raw.split_once(" => ") {
        Some((_, new)) => new.to_string(),
        None => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_dashes_mark_a_tracked_file_binary() {
        let numstat = "3\t1\tsrc/a.rs\n-\t-\tproof/shot.png\n";
        let name_status = "M\tsrc/a.rs\nA\tproof/shot.png\n";
        let files = merge_diff(numstat, name_status);
        assert_eq!(files.len(), 2);
        assert!(!files[0].binary);
        assert_eq!((files[0].adds, files[0].dels), (3, 1));
        assert!(files[1].binary);
        assert_eq!((files[1].adds, files[1].dels), (0, 0));
    }

    #[test]
    fn a_renamed_file_keeps_its_counts_and_binary_flag() {
        let numstat = "-\t-\timg/{old.png => new.png}\n2\t0\ta.txt => b.txt\n";
        let name_status = "R090\timg/old.png\timg/new.png\nR095\ta.txt\tb.txt\n";
        let files = merge_diff(numstat, name_status);
        assert_eq!(files[0].path, "img/new.png");
        assert!(files[0].binary);
        assert_eq!(files[0].renamed_from.as_deref(), Some("img/old.png"));
        assert_eq!(files[1].path, "b.txt");
        assert_eq!(files[1].adds, 2);
        assert!(!files[1].binary);
    }

    #[test]
    fn numstat_rename_paths_resolve_to_the_new_side() {
        assert_eq!(numstat_new_path("plain/path.rs"), "plain/path.rs");
        assert_eq!(numstat_new_path("a.rs => b.rs"), "b.rs");
        assert_eq!(numstat_new_path("src/{a => b}/x.rs"), "src/b/x.rs");
        assert_eq!(numstat_new_path("src/{ => sub}/x.rs"), "src/sub/x.rs");
        assert_eq!(numstat_new_path("src/{sub => }/x.rs"), "src/x.rs");
    }

    fn committed_repo(bytes: &[u8]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@e"])
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("shot.png"), bytes).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        dir
    }

    #[test]
    fn file_bytes_at_reads_a_binary_file_as_it_was() {
        let bytes = b"\x89PNG\r\n\x1a\n\x00\xff\xfe\x80binary".to_vec();
        let dir = committed_repo(&bytes);
        // Changed since: the read is of the commit, not the working tree.
        std::fs::write(dir.path().join("shot.png"), b"new").unwrap();
        let git = GitWorktrees::new(crate::SystemRunner);
        assert_eq!(git.file_bytes_at(dir.path(), "HEAD", "shot.png"), Some(bytes));
        assert_eq!(git.file_bytes_at(dir.path(), "HEAD", "missing.png"), None);
    }

    #[test]
    fn file_bytes_at_refuses_an_option_like_rev_and_a_file_over_the_cap() {
        let dir = committed_repo(&[0u8; 64]);
        let git = GitWorktrees::new(crate::SystemRunner);
        assert_eq!(git.file_bytes_at(dir.path(), "--output=/tmp/x", "shot.png"), None);
        assert_eq!(git.file_bytes_capped(dir.path(), "HEAD", "shot.png", 63), None);
        assert_eq!(
            git.file_bytes_capped(dir.path(), "HEAD", "shot.png", 64),
            Some(vec![0u8; 64])
        );
    }

    #[test]
    fn an_untracked_file_with_a_nul_byte_is_binary() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), b"\x89PNG\x00\x01\x02").unwrap();
        std::fs::write(dir.path().join("notes.md"), "one\ntwo\n").unwrap();
        let git = GitWorktrees::new(crate::SystemRunner);
        let png = git
            .untracked_summary(dir.path(), Path::new("shot.png"))
            .unwrap();
        assert!(png.binary);
        assert_eq!(png.adds, 0);
        let md = git
            .untracked_summary(dir.path(), Path::new("notes.md"))
            .unwrap();
        assert!(!md.binary);
        assert_eq!(md.adds, 2);
    }
}
