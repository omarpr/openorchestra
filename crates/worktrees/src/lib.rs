//! worktrees — git worktree manager + on-disk registry (architecture §6.1).
//!
//! Headless and UI-free (like `forge`/`status-watch`), so the same backend can
//! drive the GPUI app and batch evals. Three layers:
//!
//! - [`Registry`] — the persisted index of worktrees (repo, branch, session,
//!   avatar, PR, lifecycle state). Renames/avatar edits are registry-only.
//! - [`GitWorktrees`] — git operations (`worktree add/remove`, `branch -D`,
//!   status, merge-base diff) behind an injectable [`CommandRunner`].
//! - [`Manager`] — ties the two together for the create / archive / delete
//!   lifecycle flows (§6.1 D6), keeping git and the registry in step.
//!
//! One task = one or more member worktrees (§6.1). Worktree dirs live under
//! `<worktrees_root>/<repo>/<task_slug>`.

mod git;
mod hooks;
mod hooks_move;
mod login_shell;
mod private_files;
mod ready_made;
mod ready_scripts;
mod registry;
mod runner;
mod tasks;

pub use git::{
    is_safe_ref, Change, Diff, DiffFile, GitError, GitStatus, GitWorktrees, PushState,
    RebaseOutcome, WorktreeListEntry, MAX_FILE_BYTES, MAX_UNTRACKED_FILES, READ_ONLY_HARDENING,
};
pub use hooks::{
    classify_hook_script, clear_hooks, committed_hooks_path, ensure_hook_script, has_home_hooks,
    format_visible_setup_runner, hook_script_path, local_hooks_base, local_hooks_path,
    local_scripts_dir, merge_hooks_replace, repo_hooks_base, repo_scripts_dir, shell_export_line,
    copy_approved_scripts, visible_setup_shell_line, visible_setup_shell_line_for, write_visible_setup_runner, ApprovedScript, HookEnv, HookPhase, HookScriptPhase,
    HookTrust, HooksConfig, HooksError, HooksFile, ScriptBytes, ScriptReview, TaskHooks,
};
pub use hooks_move::{
    legacy_repo_hooks, move_repo_hooks_home, repo_hooks_need_move, scan_repo_hooks, MoveOutcome,
    MoveReport,
    RepoHookFile, FROM_REPO_DIR,
};
pub use login_shell::{
    fish_quote, interactive_login_command, launch_line, launch_script, posix_quote, LaunchLine,
    LoginShell, ShellFamily, LAUNCH_ARG_PREFIX,
};
pub use private_files::{ensure_private_dir, remove_if_present, replace_file, write_new_file};
pub use ready_made::{
    pair_drops_listed_scripts, pair_needs_confirm, write_script_pair, ScriptPair, READY_MADE, SBX,
};
pub use ready_scripts::{
    env_phases_untouched, ready_pair, ready_pairs, write_ready_pair, ReadyPair,
};
pub use registry::{
    AgentKind, Avatar, Registry, RegistryError, RepoGroup, WorktreeEntry, AVATAR_PALETTE_LEN,
};
pub use runner::{BytesOutput, CommandOutput, CommandRunner, SystemRunner};
pub use tasks::{
    archive_task, restore_block, restore_task, worktree_restore_block, attached_images_section, create_task, delete_task, ensure_task_agent_context, ensure_task_agent_context_for,
    migrate_worktrees_to_tasks, mirror_attachments, open_existing_in_task_folder, open_in_task_folder, read_task_attachments, read_task_brief,
    replace_attachments, save_attachments, task_agent_context, task_agent_context_path,
    task_agent_context_md, task_attachments_dir, task_brief_path, task_coordinator_dir,
    task_name_slug, task_needs_agent_context, task_setup_exit_path, task_setup_runner_path, task_app_dir, ensure_task_app_dir, task_script_copies_dir, remove_task_app_dir, remove_legacy_task_files, worktree_attachment_paths, worktree_attachments_dir,
    write_task_agent_context, write_task_brief, read_task_linear,
    write_task_linear, read_task_github, write_task_github, GithubIssueRef, Attachment, LinearTicketRef, CreateTaskMember, CreateTaskRequest, Task, TaskError, TaskMember, TaskStore,
};

use std::path::{Path, PathBuf};

/// A request to create a new worktree (one task).
#[derive(Debug, Clone)]
pub struct CreateRequest {
    /// Repo display name (main checkout dir name).
    pub repo: String,
    /// Absolute path to the repo's main checkout.
    pub repo_root: PathBuf,
    pub task_slug: String,
    pub branch: String,
    /// Base ref to branch from (e.g. `origin/main`); `None` = current HEAD.
    pub base_ref: Option<String>,
    /// Creation time in epoch seconds, as the app writes it (caller-supplied
    /// — no clock in this crate).
    pub created_at: String,
    /// Which agent CLI this worktree will run (§4.5). Defaults to pi.
    pub agent_kind: AgentKind,
}

/// Errors from the lifecycle flows.
#[derive(Debug)]
pub enum WorktreeError {
    Git(GitError),
    Registry(RegistryError),
    Io(std::io::Error),
    /// The referenced worktree id is not in the registry.
    NotFound(String),
    /// A restore that would refuse before touching anything.
    Restore(RestoreBlock),
}

/// Why an archived worktree cannot be restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreBlock {
    /// Something already lives at the worktree's old path.
    PathExists(PathBuf),
    /// The branch is neither local nor on origin.
    BranchGone(String),
}

impl std::fmt::Display for RestoreBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RestoreBlock::PathExists(path) => {
                write!(f, "Its folder {} already exists", path.display())
            }
            RestoreBlock::BranchGone(branch) => write!(f, "Its branch {branch} is gone"),
        }
    }
}

impl std::fmt::Display for WorktreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorktreeError::Git(e) => write!(f, "{e}"),
            WorktreeError::Registry(e) => write!(f, "{e}"),
            WorktreeError::Io(e) => write!(f, "{e}"),
            WorktreeError::NotFound(id) => write!(f, "worktree {id:?} not found"),
            WorktreeError::Restore(block) => write!(f, "{block}"),
        }
    }
}

impl std::error::Error for WorktreeError {}

impl From<GitError> for WorktreeError {
    fn from(e: GitError) -> Self {
        WorktreeError::Git(e)
    }
}
impl From<RegistryError> for WorktreeError {
    fn from(e: RegistryError) -> Self {
        WorktreeError::Registry(e)
    }
}
impl From<std::io::Error> for WorktreeError {
    fn from(e: std::io::Error) -> Self {
        WorktreeError::Io(e)
    }
}

/// Ties [`Registry`] + [`GitWorktrees`] together for the lifecycle flows.
/// Each mutating flow performs the git op first, then updates + persists the
/// registry, so a git failure never leaves a phantom registry entry.
pub struct Manager<R: CommandRunner> {
    pub registry: Registry,
    git: GitWorktrees<R>,
    worktrees_root: PathBuf,
}

impl<R: CommandRunner> Manager<R> {
    pub fn new(
        registry: Registry,
        git: GitWorktrees<R>,
        worktrees_root: impl Into<PathBuf>,
    ) -> Self {
        Manager {
            registry,
            git,
            worktrees_root: worktrees_root.into(),
        }
    }

    pub fn git(&self) -> &GitWorktrees<R> {
        &self.git
    }

    /// Where a worktree's dir lives: `<worktrees_root>/<repo>/<task_slug>`.
    pub fn worktree_path(&self, repo: &str, task_slug: &str) -> PathBuf {
        self.worktrees_root.join(repo).join(task_slug)
    }

    /// Create a worktree: `git worktree add` then register + persist.
    pub fn create(&mut self, req: CreateRequest) -> Result<String, WorktreeError> {
        let id = self.register_worktree(req)?;
        self.registry.save()?;
        Ok(id)
    }

    /// Register a new checkout in memory so task creation can persist all its
    /// members together.
    fn register_worktree(&mut self, req: CreateRequest) -> Result<String, WorktreeError> {
        let id = WorktreeEntry::id_for(&req.repo, &req.task_slug);
        if self.registry.get(&id).is_some() {
            return Err(RegistryError::Duplicate(id).into());
        }
        let path = self.worktree_path(&req.repo, &req.task_slug);
        self.git
            .add_worktree(&req.repo_root, &path, &req.branch, req.base_ref.as_deref())?;

        let entry = WorktreeEntry {
            id: id.clone(),
            repo: req.repo,
            repo_root: req.repo_root,
            branch: req.branch,
            avatar: Avatar::from_slug(&req.task_slug),
            name: req.task_slug.clone(),
            task_slug: req.task_slug,
            path,
            session_file: None,
            pr_number: None,
            created_at: req.created_at,
            archived: false,
            agent_kind: req.agent_kind,
            task_id: None,
            archived_at: None,
        };
        self.registry.add(entry)?;
        Ok(id)
    }

    /// Attach an entry to a task (registry-only).
    pub fn set_task_id(&mut self, id: &str, task_id: Option<String>) -> Result<(), WorktreeError> {
        self.registry
            .get_mut(id)
            .ok_or_else(|| WorktreeError::NotFound(id.to_string()))?
            .task_id = task_id;
        Ok(())
    }

    /// Archive: remove the worktree dir, keep the branch + registry entry
    /// (marked archived) — the default end-of-task action (§6.1 D6, §6.4).
    pub fn archive(&mut self, id: &str) -> Result<(), WorktreeError> {
        let (repo_root, path) = self.entry_paths(id)?;
        self.git.remove_worktree(&repo_root, &path)?;
        self.registry.mark_archived(id)?;
        self.registry.save()?;
        Ok(())
    }

    /// Restore an archived worktree at its recorded path on its recorded
    /// branch: the local branch if it exists, else `origin/<branch>`. Never
    /// overwrites an existing path.
    pub fn restore(&mut self, id: &str) -> Result<(), WorktreeError> {
        let entry = self
            .registry
            .get(id)
            .ok_or_else(|| WorktreeError::NotFound(id.to_string()))?
            .clone();
        if entry.path.exists() {
            return Err(WorktreeError::Restore(RestoreBlock::PathExists(entry.path)));
        }
        if self.git.local_branch_exists(&entry.repo_root, &entry.branch) {
            self.git
                .add_existing_worktree(&entry.repo_root, &entry.path, &entry.branch)?;
        } else if self.git.remote_has_branch(&entry.repo_root, &entry.branch)? {
            self.git
                .add_worktree_from_remote(&entry.repo_root, &entry.path, &entry.branch)?;
        } else {
            return Err(WorktreeError::Restore(RestoreBlock::BranchGone(
                entry.branch,
            )));
        }
        self.registry.mark_active(id)?;
        if let Err(error) = self.registry.save() {
            // Undo this restore, or its folder would block the next one
            // (a caller rolls back only the members that succeeded).
            let _ = self.git.remove_worktree(&entry.repo_root, &entry.path);
            let _ = self.registry.mark_archived(id);
            let _ = self.registry.set_archived_at(id, entry.archived_at);
            return Err(error.into());
        }
        Ok(())
    }

    /// Delete: destroy the worktree dir, its branch, and the registry entry —
    /// for abandoned experiments, behind a confirm in the UI (§6.1 D6).
    pub fn delete(&mut self, id: &str) -> Result<(), WorktreeError> {
        self.remove_registered_worktree(id)?;
        self.registry.save()?;
        Ok(())
    }

    fn remove_registered_worktree(&mut self, id: &str) -> Result<(), WorktreeError> {
        let entry = self
            .registry
            .get(id)
            .ok_or_else(|| WorktreeError::NotFound(id.to_string()))?
            .clone();
        self.git.remove_worktree(&entry.repo_root, &entry.path)?;
        self.git.delete_branch(&entry.repo_root, &entry.branch)?;
        self.registry.remove(id);
        Ok(())
    }

    fn entry_paths(&self, id: &str) -> Result<(PathBuf, PathBuf), WorktreeError> {
        let entry = self
            .registry
            .get(id)
            .ok_or_else(|| WorktreeError::NotFound(id.to_string()))?;
        Ok((entry.repo_root.clone(), entry.path.clone()))
    }
}

/// Convenience: the default-branch merge-base ref for a worktree's diff, i.e.
/// `origin/<default>` when a remote exists, else the local default branch.
pub fn diff_base_ref<R: CommandRunner>(
    git: &GitWorktrees<R>,
    repo_root: &Path,
) -> Result<String, GitError> {
    let default = git.default_branch(repo_root)?;
    Ok(format!("origin/{default}"))
}

#[cfg(all(test, unix))]
mod private_state_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn state_files_written_under_the_data_folder_are_private() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("state");
        let registry = Registry::new_at(data.join("registry.json"));
        registry.save().unwrap();
        TaskStore::new_at(data.join("tasks.json")).save().unwrap();
        HookTrust::approve(&data, "/repo", "print").unwrap();
        let pair = ready_pairs().first().unwrap();
        write_ready_pair(&data, "app", pair).unwrap();
        ensure_hook_script(HookScriptPhase::Setup, &data, "app").unwrap();
        for file in [
            data.join("registry.json"),
            data.join("tasks.json"),
            HookTrust::path(&data),
            local_hooks_path(&data, "app"),
        ] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        for script in [HookScriptPhase::Start, HookScriptPhase::Stop, HookScriptPhase::Setup] {
            let path = hook_script_path(script, &data, "app");
            assert_eq!(mode(&path), 0o700, "{}", path.display());
        }
        for dir in [data.join("hooks"), local_hooks_base(&data, "app")] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
    }

    #[test]
    fn task_folders_made_during_a_session_are_private() {
        let tmp = tempfile::tempdir().unwrap();
        let tasks = tmp.path().join("state").join("tasks");
        write_task_brief(&tasks, "one", "do it", &[]).unwrap();
        let ticket = LinearTicketRef { id: "i".into(), identifier: "ENG-1".into(), url: "https://x".into() };
        write_task_linear(&tasks, "two", Some(&ticket)).unwrap();
        let issue = GithubIssueRef { repo: "o/r".into(), number: 1, url: "https://x".into(), repo_dir: "/r".into() };
        write_task_github(&tasks, "three", Some(&issue)).unwrap();
        for dir in [tasks.clone(), tasks.join("one"), tasks.join("two"), tasks.join("three")] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
    }
}
