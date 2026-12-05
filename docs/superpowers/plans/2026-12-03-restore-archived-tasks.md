# Restore archived tasks Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** List archived tasks in the app and restore one (worktrees re-created from their kept branches at the same paths) or delete it for good.

**Architecture:** The `worktrees` crate gains the reverse of archive: a git call that adds a worktree for an existing branch, a branch-availability check, `Manager::restore` and `restore_task` with rollback, and an `archived_at` stamp. The app drives restore off the UI thread like task creation, then refreshes, selects and runs setup hooks. The sidebar gets an "Archived tasks (N)" entry opening a list dialog.

**Tech Stack:** Rust, GPUI (harness-app), git via `worktrees::GitWorktrees` / `CommandRunner`.

**Spec:** `docs/superpowers/specs/2026-12-03-restore-archived-tasks-design.md`

## Global Constraints

- `crates/harness-app` is its own Cargo workspace: from that directory run `cargo test --bin harness-app` and `cargo clippy --bin harness-app -- -D warnings`. Never run `cargo fmt` there. Root crate: `cargo test -p worktrees` and `cargo clippy -p worktrees --all-targets -- -D warnings`.
- git positionals after `--` (as `add_worktree` does). No git call on the UI thread.
- Restore re-creates each member at its recorded `path` on its recorded `branch`. It never overwrites: an existing path is a refusal. All-or-nothing: on any member failure, members already re-created are removed again (worktree removed, entry re-marked archived) and the task stays archived.
- Branch source order: local branch; else `origin/<branch>` after `git fetch origin <branch>`; else not restorable.
- Exact copy: entry `Archived tasks ({n})`; dialog title `Archived tasks`; buttons `Restore`, `Delete…`; refusal reasons `Its folder {path} already exists` and `Its branch {branch} is gone`; success note `restored ‘{name}’`.
- Each user-visible commit adds one line under `## Unreleased` → `### Added` in `CHANGELOG.md`.
- Implementers never commit, never change git state of this repo, never dispatch subagents, never start the app or touch the user's tmux.

## Review Focus

1. A member's branch was deleted locally but exists on origin → restore uses it; deleted both places → Restore disabled with the reason, nothing changed on disk. Tests in Task 1.
2. Two-member task where the second member fails → the first member's worktree is removed again and both stay archived. Test in Task 1.
3. Old path occupied by a folder → refusal, the folder untouched. Test in Task 1.
4. Archived task with a factory run history → restore keeps its runs on the board (only the archived flag flips). Check in Task 2.
5. Deleting an archived task whose folders are already gone goes through the existing Delete confirmation and succeeds. Test/check in Task 2.

---

### Task 1: worktrees can restore an archived task

**Files:**
- Modify: `crates/worktrees/src/git.rs`, `crates/worktrees/src/lib.rs`, `crates/worktrees/src/registry.rs`, `crates/worktrees/src/tasks.rs`
- Test: the crate's existing test files for git/manager/tasks (follow where `archive_task` is tested)

**Interfaces:**
- Produces:
  - `GitWorktrees::add_existing_worktree(&self, repo_root: &Path, path: &Path, branch: &str) -> Result<(), GitError>` — `git worktree add -- <path> <branch>`.
  - `GitWorktrees::add_worktree_from_remote(&self, repo_root: &Path, path: &Path, branch: &str) -> Result<(), GitError>` — `git fetch origin -- <branch>` then `git worktree add --no-track -b <branch> -- <path> origin/<branch>`.
  - `GitWorktrees::local_branch_exists(&self, repo_root: &Path, branch: &str) -> bool` (`git rev-parse --verify --quiet refs/heads/<branch>`, read-only hardening like other reads).
  - `pub enum RestoreBlock { PathExists(PathBuf), BranchGone(String) }` with `Display` giving the exact refusal copy.
  - `Registry::mark_active(&mut self, id: &str) -> Result<(), RegistryError>`; `TaskStore::mark_active(&mut self, id: &str) -> Result<(), TaskError>`.
  - `Task.archived_at: Option<String>` (`#[serde(default)]`); `TaskStore::set_archived_at(&mut self, id: &str, at: Option<String>) -> Result<(), TaskError>`; `archive_task` gains `archived_at: &str` and stamps it.
  - `Manager::restore(&mut self, id: &str) -> Result<(), WorktreeError>` — refuses `PathExists`; local branch → `add_existing_worktree`; else `add_worktree_from_remote`; failure there → `BranchGone`; then `registry.mark_active` + save.
  - `pub fn restore_task<R: CommandRunner>(manager: &mut Manager<R>, store: &mut TaskStore, task_id: &str) -> Result<(), TaskError>` — restores every archived member in order; on a failure re-archives the ones it restored (`Manager::archive`) and returns the first error; on success `mark_active`, clears `archived_at`, saves.
  - `pub fn restore_block<R: CommandRunner>(manager: &Manager<R>, task: &Task) -> Option<RestoreBlock>` — the first reason a restore would refuse without touching anything (path exists; branch neither local nor known as `refs/remotes/origin/<branch>` locally — no fetch here).

- [ ] **Step 1: Failing tests** (real temporary git repos, as existing worktrees tests do): `restore_recreates_the_worktree_at_its_path_on_its_branch` (archive then restore; HEAD of the new worktree is the branch's commit; entry and task active), `restore_uses_origin_when_the_local_branch_is_gone` (a bare "origin" with the branch; local branch deleted after archive), `restore_refuses_when_the_branch_is_gone_everywhere` (`BranchGone`, nothing created), `restore_refuses_an_existing_path` (folder untouched), `a_failed_member_rolls_back_the_restored_ones` (two members, second's branch gone → first's folder removed, both entries archived, task archived), `archive_stamps_archived_at_and_restore_clears_it`, `old_task_files_load_without_archived_at`.
- [ ] **Step 2: Run** `cargo test -p worktrees` — fail.
- [ ] **Step 3: Implement.** Update `archive_task`'s callers in the crate and its tests for the new parameter.
- [ ] **Step 4: Run** `cargo test -p worktrees` and its clippy — pass. Also `cargo check` from `crates/harness-app` (it calls `archive_task` / `mark_archived`) and fix call sites minimally.

### Task 2: the app restores and deletes archived tasks

**Files:**
- Modify: `crates/harness-app/src/workspace/lifecycle.rs` (stamp `archived_at` when a task is archived), `crates/harness-app/src/workspace/actions/tasks.rs` (restore action), new `crates/harness-app/src/workspace/ui/archived_tasks.rs` (dialog), `crates/harness-app/src/workspace/ui/sidebar.rs` (entry), the file that renders dialogs (where `render_end_confirm` is called), `crates/harness-app/src/workspace.rs` (dialog state), `CHANGELOG.md`, `README.md`

**Interfaces:**
- Consumes: Task 1's `restore_task`, `restore_block`, `set_archived_at`, `Task.archived_at`.
- Produces: `pub(crate) fn restore_task_action(&mut self, task_id: String, window: &mut Window, cx: &mut Context<Self>)`; `pub(crate) struct ArchivedTasksDialog { query: String /* or the app's text input entity */, restoring: Option<String> }`; pure `pub(crate) fn archived_rows(tasks: &[Task], query: &str) -> Vec<ArchivedRow>` with `ArchivedRow { id, name, repos: String, when: String /* archived_at, else created_at, formatted like elsewhere in the sidebar */ }`, sorted most recently archived first (falling back to created), filtered case-insensitively by name or repo.

Behaviour:
- Archive (lifecycle's end flow, Archive kind, when the whole task ended) stamps `archived_at` with the current time in the format `created_at` uses.
- Restore: refuses (button disabled, reason as subtitle) when `restore_block` says so; otherwise runs `restore_task` off the UI thread (take the manager/store work the way `create_named` / the end flow do theirs — follow whichever pattern keeps `self.manager`/`self.task_store` consistent; if they're only usable on the UI thread, run only the git calls in the background and say so), then on success: `refresh`, `select(Selection::Task { task_id, member_id: None })`, `run_visible_setup_hooks`, `ensure_task_broker` for multi-member tasks, `sync_pr_watch` happens through refresh, note `restored ‘{name}’`, `reload_factory_board`. On failure: `set_error_note` with the error; the task stays archived.
- Delete…: `request_end(task_id, EndKind::Delete, window, cx)` — the existing confirmation and flow.
- Sidebar: `Archived tasks ({n})` at the bottom, near the Factories/Workflows entries and styled like them, hidden when there are none; it opens the dialog. The dialog: title, search input, rows with name, repos, when, Restore, Delete…; Escape/Cancel closes.
- CHANGELOG `### Added`: `- Archived tasks can be restored: Archived tasks in the sidebar lists them, and Restore brings a task's worktrees back from their kept branches at the same folders (from GitHub if a branch is gone locally), so agents can pick up their earlier conversations. Delete… removes one for good.`
- README: one sentence in the Parallel tasks bullet saying archived tasks keep their branches and can be restored from the sidebar.

- [ ] **Step 1: Failing tests:** `archived_rows_sort_newest_first_and_filter` (name and repo match, case-insensitive, fallback to created), `archive_stamps_archived_at` if reachable as a pure helper.
- [ ] **Step 2: Run** — fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the app tests and clippy — pass.
