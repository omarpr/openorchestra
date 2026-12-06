//! Ending a task: archive (worktree folder goes, branch stays) or delete
//! (folder and branch go).
//!
//! Both used to run on the render thread straight from the card menu: teardown
//! hooks (arbitrary user scripts), `git worktree remove --force` and, for
//! delete, `git branch -D`, behind nothing more than a second click on
//! "Confirm delete?". `--force` discards uncommitted changes, and `-D` discards
//! commits that never reached a remote — so a misclick could silently destroy
//! work, and a slow teardown script froze the window while it ran.
//!
//! Now:
//! 1. [`HarnessWorkspace::request_end`] measures what would be lost
//!    (uncommitted files, unpushed commits) off-thread.
//! 2. Delete always asks, naming those losses. Archive asks only when it would
//!    discard uncommitted changes; otherwise it just goes.
//! 3. [`HarnessWorkspace::start_end`] runs hooks and git off-thread, then
//!    updates the registry and task store on the UI thread.

use super::*;

use worktrees::{CommandRunner, HookTrust, HooksError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndKind {
    Archive,
    Delete,
}

impl EndKind {
    pub(crate) fn verb(self) -> &'static str {
        match self {
            EndKind::Archive => "Archive",
            EndKind::Delete => "Delete",
        }
    }
    /// For the row's pill while it runs.
    pub(crate) fn doing_label(self) -> &'static str {
        match self {
            EndKind::Archive => "ARCHIVING",
            EndKind::Delete => "DELETING",
        }
    }
    pub(crate) fn doing(self) -> &'static str {
        match self {
            EndKind::Archive => "archiving",
            EndKind::Delete => "deleting",
        }
    }
}

/// One member worktree that is going away.
#[derive(Clone, Debug)]
pub(crate) struct EndingMember {
    pub worktree_id: String,
    pub repo: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub task_slug: String,
    pub task_id: Option<String>,
    /// What "pushed" is measured against when the branch has no upstream.
    pub fallback_ref: String,
}

/// Everything needed to end one task (or lone worktree), captured up front so
/// the background half never touches the workspace.
#[derive(Clone, Debug)]
pub(crate) struct EndPlan {
    pub kind: EndKind,
    /// Task id, or the worktree id for a worktree outside any task.
    pub id: String,
    pub task_id: Option<String>,
    pub title: String,
    pub members: Vec<EndingMember>,
    pub home_worktree: Option<PathBuf>,
    pub task_slug: Option<String>,
    pub member_paths: Vec<(String, PathBuf)>,
    /// The task is archived already: its teardown ran when it was archived.
    pub task_archived: bool,
    /// The task's open environments, stopped before anything else. Filled
    /// in by `start_end` (they may change while a confirmation waits).
    pub envs: Vec<super::environments::EnvStopJob>,
}

/// What ending one member would throw away.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Loss {
    pub repo: String,
    pub branch: String,
    pub dirty: usize,
    /// Commits on the branch that are on no remote (only lost by delete).
    pub unpushed: usize,
}

/// A pending end, waiting for its loss check and then the user's answer.
#[derive(Clone, Debug)]
pub(crate) struct EndConfirm {
    pub plan: EndPlan,
    /// `None` while the check is still running; the dialog waits for it.
    pub losses: Option<Vec<Loss>>,
    /// For a delete, how many factory runs the task has on disk (counted
    /// with the losses); their history leaves Factories with it. 0 for an
    /// archive, or a worktree outside any task.
    pub factory_runs: usize,
    /// The task is archived already, so archiving instead would keep
    /// nothing more.
    pub archived: bool,
}

/// Whether `losses` means the user must be asked before `kind` proceeds.
pub(crate) fn needs_confirmation(kind: EndKind, losses: &[Loss]) -> bool {
    match kind {
        // Delete is never silent: even a clean branch is gone for good.
        EndKind::Delete => true,
        // Archive keeps the branch, so only uncommitted work is at stake.
        EndKind::Archive => losses.iter().any(|l| l.dirty > 0),
    }
}

/// The delete confirmation's line about the task's factory history, for
/// `runs` runs on disk; `None` when it has none.
pub(crate) fn factory_history_line(runs: usize) -> Option<String> {
    match runs {
        0 => None,
        1 => Some("Its 1 factory run and its history will be removed from Factories.".into()),
        n => Some(format!(
            "Its {n} factory runs and their history will be removed from Factories."
        )),
    }
}

/// Whether the confirmation for `kind` offers **Archive instead**: a delete
/// of a task that is not archived yet and has factory runs, whose history
/// archiving keeps in Factories.
pub(crate) fn offers_archive_instead(kind: EndKind, runs: usize, archived: bool) -> bool {
    kind == EndKind::Delete && runs > 0 && !archived
}

/// Measure what ending each member would lose. Blocking: run off-thread.
fn measure_losses(members: &[EndingMember]) -> Vec<Loss> {
    let git = GitWorktrees::new(SystemRunner);
    members
        .iter()
        .filter(|m| on_disk(&m.path) == OnDisk::Worktree)
        .map(|m| Loss {
            repo: m.repo.clone(),
            branch: m.branch.clone(),
            dirty: git
                .status(&m.path, None)
                .map(|s| s.dirty_files)
                .unwrap_or(0),
            unpushed: git.push_state(&m.path, &m.fallback_ref).unpushed,
        })
        .collect()
}

/// What the background half reports back.
struct EndOutcome {
    /// Members whose worktree (and, for delete, branch) is gone.
    done: Vec<String>,
    errors: Vec<String>,
    /// Each environment stopped first: its job's key, the launch it
    /// stopped (an archive's stop may find another open), and how it went.
    envs: Vec<(super::environments::StopKey, u64, super::environments::StopResult)>,
}

/// The repo's hooks if it has teardown scripts to run, `None` if it has none,
/// or the message to show when they can't run.
///
/// Trust covers a repo's whole hooks file, so a repo with untrusted *setup*
/// scripts fails `load_trusted` even when its teardown list is empty. That
/// isn't worth a warning at delete time: nothing was skipped.
fn teardown_hooks(
    repo_root: &Path,
    data_dir: &Path,
    repo: &str,
) -> Result<Option<(HooksConfig, worktrees::ScriptBytes)>, String> {
    match HooksConfig::load_trusted_bytes(repo_root, data_dir, repo) {
        Ok((hooks, _)) if hooks.teardown.is_empty() => Ok(None),
        Ok(loaded) => Ok(Some(loaded)),
        // Never approved: skip their scripts, not the removal.
        Err(HooksError::Untrusted { .. }) => {
            let has_teardown = HooksConfig::load(repo_root, data_dir, repo)
                .map(|c| !c.teardown.is_empty())
                .unwrap_or(true);
            if has_teardown {
                Err(format!("{repo}: teardown skipped (hooks not trusted)"))
            } else {
                Ok(None)
            }
        }
        Err(e) => Err(format!("{repo} hooks: {e}")),
    }
}

/// Where the copies of the teardown scripts `plan` runs go, made afresh
/// (mode 0700): the task's app-only folder, or for a plain worktree a
/// folder beside its setup runner in `worktree-setup/`. Never a folder an
/// agent works in.
fn teardown_copies_dir(data_dir: &Path, plan: &EndPlan) -> std::io::Result<PathBuf> {
    let dir = match &plan.task_slug {
        Some(slug) => {
            let tasks_root = data_dir.join("tasks");
            worktrees::ensure_task_app_dir(&tasks_root, slug)?;
            let scripts = worktrees::task_script_copies_dir(&tasks_root, slug);
            worktrees::ensure_private_dir(&scripts)?;
            scripts.join("teardown")
        }
        None => {
            let parent = data_dir.join("worktree-setup");
            worktrees::ensure_private_dir(&parent)?;
            parent.join(format!("{}.teardown.d", plan.id.replace('/', "--")))
        }
    };
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    worktrees::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Run task `slug`'s teardown as approved: a copy of the bytes its approval
/// check read, made in `copies`, runs in the task folder. Never approved
/// (or changed since): the script is skipped, not the removal. Returns the
/// errors to show.
fn run_task_teardown<R: CommandRunner>(
    runner: &R,
    data_dir: &Path,
    slug: &str,
    copies: &Path,
    member_paths: &[(String, PathBuf)],
) -> Vec<String> {
    let task_dir = worktrees::task_coordinator_dir(&data_dir.join("tasks"), slug);
    let (hooks, bytes) = match TaskHooks::load_trusted_bytes(data_dir, slug) {
        Ok(loaded) => loaded,
        Err(HooksError::Untrusted { .. }) => {
            if TaskHooks::load(data_dir, slug).teardown.is_some() {
                return vec!["task teardown skipped (not approved)".to_string()];
            }
            return Vec::new();
        }
        Err(e) => return vec![format!("task hooks: {e}")],
    };
    if hooks.teardown.is_none() {
        return Vec::new();
    }
    let teardown = TaskHooks { setup: None, teardown: hooks.teardown };
    let copy = match teardown.approved_copies(&bytes, copies) {
        Ok(copy) => copy,
        Err(e) => return vec![format!("task teardown: {e}")],
    };
    match copy.run_teardown(runner, &task_dir, member_paths) {
        Ok(()) => Vec::new(),
        Err(e) => vec![format!("task teardown: {e}")],
    }
}

/// Run member `m`'s approved teardown scripts from copies of their
/// approved bytes made in `copies`.
fn run_member_teardown<R: CommandRunner>(
    runner: &R,
    data_dir: &Path,
    m: &EndingMember,
    env: &HookEnv,
    copies: &Path,
) -> Result<(), String> {
    let Some((hooks, bytes)) = teardown_hooks(&m.repo_root, data_dir, &m.repo)? else {
        return Ok(());
    };
    let copies = worktrees::copy_approved_scripts(copies, &hooks.teardown, &bytes)
        .map_err(|e| format!("{} teardown: {e}", m.repo))?;
    let run = HooksConfig {
        teardown: copies.into_iter().map(|c| c.copy).collect(),
        ..Default::default()
    };
    run.run_teardown(runner, env).map_err(|e| format!("{} teardown: {e}", m.repo))
}

/// Remove folder `dir` and what is in it; one already gone is fine.
fn remove_dir_if_present(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The task's environments' stops, then teardown hooks, then git.
/// Blocking: run off-thread.
///
/// A stop runs whatever its approval: it is the copy approved at Start
/// (teardown's skip rule never applies to it). It runs while its Start tab
/// is still there, then ends that tab's session; a Stop already in flight
/// is waited for. A failed one does not stop the archive or removal; its
/// environment is left running.
fn run_end(plan: &EndPlan, data_dir: &Path) -> EndOutcome {
    let git = GitWorktrees::new(SystemRunner);
    let mut errors = Vec::new();
    let envs: Vec<(super::environments::StopKey, u64, super::environments::StopResult)> = plan
        .envs
        .iter()
        .map(|job| {
            let result = job.run();
            (job.key.clone(), job.launch(), result)
        })
        .collect();
    for (key, _, result) in &envs {
        if result.is_err() {
            errors.push(format!("environment {} left running", key.name));
        }
    }

    // Teardown runs only the approved bytes, from copies in a folder only
    // the app writes.
    let copies = teardown_copies_dir(data_dir, plan);
    if let Err(e) = &copies {
        errors.push(format!("teardown skipped: {e}"));
    }
    let copies = copies.ok();
    // An archived task's teardown ran when it was archived: deleting it
    // later doesn't run it again.
    if let Some(slug) = plan.task_slug.as_ref().filter(|_| !plan.task_archived)
        && let Some(copies) = &copies
    {
        errors.extend(run_task_teardown(
            git.runner(),
            data_dir,
            slug,
            &copies.join("task"),
            &plan.member_paths,
        ));
    }
    for (i, m) in plan.members.iter().enumerate() {
        // An archived member's folder is gone, and its teardown ran when it
        // was archived: nothing is left for the scripts to tear down.
        if on_disk(&m.path) == OnDisk::Gone {
            continue;
        }
        let env = HookEnv {
            repo_root: m.repo_root.clone(),
            worktree: m.path.clone(),
            branch: m.branch.clone(),
            task_slug: m.task_slug.clone(),
            task_id: m.task_id.clone(),
            home_worktree: plan.home_worktree.clone(),
        };
        let Some(copies) = &copies else { continue };
        if let Err(e) = run_member_teardown(git.runner(), data_dir, m, &env, &copies.join(i.to_string())) {
            errors.push(e);
        }
    }
    // The app's own files for it are made again when needed: a task's
    // app-only folder goes (its task folder is kept), and a plain
    // worktree's teardown copies.
    let cleared = match &plan.task_slug {
        Some(slug) => worktrees::remove_task_app_dir(&data_dir.join("tasks"), slug),
        None => {
            let setup = super::actions::tasks::SetupFiles::plain(data_dir, &plan.id);
            let mut gone = vec![
                worktrees::remove_if_present(&setup.runner),
                remove_dir_if_present(&setup.copies),
            ];
            if let Some(dir) = &copies {
                gone.push(remove_dir_if_present(dir));
            }
            gone.into_iter().collect()
        }
    };
    if let Err(e) = cleared {
        log::warn!("could not clear the app's files for {}: {e}", plan.title);
    }

    let mut done = Vec::new();
    for m in &plan.members {
        // Already gone (removed by hand, or a previous attempt got this far):
        // nothing for git to remove, and the registry should still let go of
        // it. A folder that is no longer a worktree is cleared if it holds
        // only the app's status files; anything else is left and named.
        let removed = match on_disk(&m.path) {
            OnDisk::Worktree => git.remove_worktree(&m.repo_root, &m.path),
            OnDisk::Gone => Ok(()),
            OnDisk::Leftover => {
                if let Err(note) = clear_leftover(&m.path) {
                    errors.push(format!("{}: {note}", m.repo));
                }
                Ok(())
            }
        };
        if let Err(e) = removed {
            errors.push(format!("{}: {e}", m.repo));
            continue;
        }
        // A branch already gone (deleted by hand: an archived task Restore
        // can't bring back) leaves nothing to delete.
        if plan.kind == EndKind::Delete
            && let Err(e) = git.delete_branch(&m.repo_root, &m.branch)
            && git.local_branch_exists(&m.repo_root, &m.branch)
        {
            errors.push(format!("{}: branch {}: {e}", m.repo, m.branch));
            continue;
        }
        done.push(m.worktree_id.clone());
    }
    EndOutcome { done, errors, envs }
}

impl HarnessWorkspace {
    /// The archive/delete running for this row, if any: keyed by task id, or
    /// by worktree id for a worktree outside any task.
    pub(crate) fn ending_for(&self, task_id: Option<&str>, worktree_id: &str) -> Option<EndKind> {
        task_id
            .and_then(|t| self.ending.get(t))
            .or_else(|| self.ending.get(worktree_id))
            .copied()
    }

    /// Build the plan for ending `id` (a task id, or a worktree id).
    fn end_plan(&self, id: &str, kind: EndKind) -> Option<EndPlan> {
        let task_id = self
            .manager
            .registry
            .get(id)
            .and_then(|e| e.task_id.clone())
            .or_else(|| self.task_store.get(id).map(|t| t.id.clone()));
        let fallback = |root: &Path| {
            self.data
                .repos
                .iter()
                .find(|r| r.repo_root == root)
                .map(|r| r.compare_ref.clone())
                .unwrap_or_else(|| "HEAD".into())
        };
        let member = |wid: &str| -> Option<EndingMember> {
            let e = self.manager.registry.get(wid)?;
            Some(EndingMember {
                worktree_id: e.id.clone(),
                repo: e.repo.clone(),
                repo_root: e.repo_root.clone(),
                path: e.path.clone(),
                branch: e.branch.clone(),
                task_slug: e.task_slug.clone(),
                task_id: e.task_id.clone(),
                fallback_ref: fallback(&e.repo_root),
            })
        };
        if let Some(tid) = task_id {
            let task = self.task_store.get(&tid)?;
            Some(EndPlan {
                kind,
                id: tid.clone(),
                task_id: Some(tid.clone()),
                title: task.name.clone(),
                // Already-archived members have nothing left on disk to end.
                members: task
                    .members
                    .iter()
                    .filter(|m| {
                        self.manager
                            .registry
                            .get(&m.worktree_id)
                            .is_some_and(|e| !e.archived || kind == EndKind::Delete)
                    })
                    .filter_map(|m| member(&m.worktree_id))
                    .collect(),
                home_worktree: task.home_path().map(Path::to_path_buf),
                task_slug: Some(task.slug.clone()),
                member_paths: task.member_paths(),
                task_archived: task.archived,
                envs: Vec::new(),
            })
        } else {
            let m = member(id)?;
            Some(EndPlan {
                kind,
                id: id.to_string(),
                task_id: None,
                title: self
                    .manager
                    .registry
                    .get(id)
                    .map(|e| e.name.clone())
                    .unwrap_or_default(),
                members: vec![m],
                home_worktree: None,
                task_slug: None,
                member_paths: Vec::new(),
                task_archived: false,
                envs: Vec::new(),
            })
        }
    }

    /// The card menu's Archive / Delete: check what would be lost, then ask
    /// (or, for a clean archive, just go).
    pub(crate) fn request_end(
        &mut self,
        id: String,
        kind: EndKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        // A task being restored is not ended under it.
        if self.ending.contains_key(&id) || self.restoring_task.as_deref() == Some(id.as_str()) {
            return;
        }
        let Some(plan) = self.end_plan(&id, kind) else {
            self.set_note(format!("{}: nothing to {}", id, kind.verb().to_lowercase()));
            cx.notify();
            return;
        };
        let members = plan.members.clone();
        // A delete takes the task's factory history out of Factories, which
        // lists the runs of single-member tasks only: those are counted with
        // the losses, off the UI thread.
        let task = plan.task_id.as_deref().and_then(|tid| self.task_store.get(tid));
        let archived = task.is_some_and(|t| t.archived);
        let runs_dir = task
            .filter(|t| kind == EndKind::Delete && factory_board::on_board(t))
            .map(|t| ::factory::runs_dir(&self.data_dir.join("tasks"), &t.slug));
        self.end_confirm = Some(EndConfirm {
            plan,
            losses: None,
            factory_runs: 0,
            archived,
        });
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let (losses, factory_runs) = cx
                .background_spawn(async move {
                    let runs = runs_dir.map_or(0, |dir| ::factory::load_runs(&dir).len());
                    (measure_losses(&members), runs)
                })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                // Cancelled, or replaced by another request, meanwhile.
                let Some(pending) = ws
                    .end_confirm
                    .as_mut()
                    .filter(|c| c.plan.id == id && c.plan.kind == kind)
                else {
                    return;
                };
                if needs_confirmation(kind, &losses) {
                    pending.losses = Some(losses);
                    pending.factory_runs = factory_runs;
                    cx.notify();
                } else {
                    let plan = pending.plan.clone();
                    ws.end_confirm = None;
                    ws.start_end(plan, window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn cancel_end(&mut self, cx: &mut Context<Self>) {
        self.end_confirm = None;
        cx.notify();
    }

    /// Tear down the UI side now, run hooks and git off-thread, then let go
    /// of the registry entries that actually went.
    pub(crate) fn start_end(&mut self, mut plan: EndPlan, window: &mut Window, cx: &mut Context<Self>) {
        self.end_confirm = None;
        // Its environments stop first, whatever their state. Their Start
        // tabs leave the panes now, so the teardown below leaves their
        // sessions to the stops, which end them after the stop scripts.
        // Their records are read as they are on disk now: one that cannot
        // be read ends nothing, so no environment is left without a stop.
        if let Some(tid) = &plan.task_id {
            match self.env_jobs_for_end(tid, cx) {
                Ok(jobs) => plan.envs = jobs,
                Err(e) => {
                    self.set_error_note(format!(
                        "‘{}’ was not {}: its environments could not be read ({e})",
                        plan.title,
                        match plan.kind {
                            EndKind::Archive => "archived",
                            EndKind::Delete => "deleted",
                        }
                    ));
                    cx.notify();
                    return;
                }
            }
        }
        self.ending.insert(plan.id.clone(), plan.kind);
        // Its agents' `oo` tokens and open requests end with it: a task's,
        // or a plain worktree's own scope.
        self.oo_task_ended(&ended_oo_scope(&plan), cx);

        if let Some(tid) = &plan.task_id {
            self.shutdown_task_broker(tid);
            // Its Factory tabs go with its panes, and their run pane too.
            self.task_run_panes.remove(tid);
            for m in &plan.members {
                let pane_key = a2a_broker::task_member_pane_key(tid, &m.worktree_id);
                self.teardown_sessions(&pane_key);
                self.panes.remove(&pane_key);
                // Queued A2A lines for a pane that is gone would otherwise be
                // injected into a re-created task's agent of the same key.
                self.a2a_pending_inject.remove(&pane_key);
                self.a2a_held_panes.remove(&pane_key);
                self.a2a_inflight.remove(&pane_key);
                // Legacy keys from pre multi-context builds.
                self.teardown_sessions(&m.worktree_id);
                self.panes.remove(&m.worktree_id);
            }
            let coordinator = a2a_broker::coordinator_pane_key(tid);
            self.teardown_sessions(&coordinator);
            self.panes.remove(&coordinator);
            self.a2a_pending_inject.remove(&coordinator);
            self.a2a_held_panes.remove(&coordinator);
            self.a2a_inflight.remove(&coordinator);
            // The coordinator's status lives in the task folder, which is
            // kept; a re-created same-slug task must not inherit its pill.
            if let Some(slug) = self.task_store.get(tid).map(|t| t.slug.clone()) {
                let dir = clear_coordinator_status(&self.data_dir.join("tasks"), &slug);
                self.conductor.forget_root(&dir);
                self.agent_status.remove(&dir);
            }
            let legacy = format!("task:{tid}");
            self.teardown_sessions(&legacy);
            self.panes.remove(&legacy);
        } else {
            self.teardown_sessions(&plan.id);
            self.panes.remove(&plan.id);
        }

        // Stay in the project you were working in rather than jumping to
        // whichever project happens to be listed first. An archived task or
        // plain worktree (deleted from Archived) was not on screen: stay
        // where you are.
        let archived = match plan.task_id.as_deref() {
            Some(tid) => self.task_store.get(tid).is_some_and(|t| t.archived),
            None => self.manager.registry.get(&plan.id).is_some_and(|e| e.archived),
        };
        if !archived
            && let Some(repo) = plan
            .members
            .first()
            .and_then(|m| self.data.repos.iter().find(|r| r.repo_root == m.repo_root))
            .or_else(|| self.data.repos.first())
            .map(|r| r.name.clone())
        {
            self.select(Selection::Main(repo), window, cx);
        }
        self.set_note(format!("{} ‘{}’…", plan.kind.doing(), plan.title));
        cx.notify();

        let data_dir = self.data_dir.clone();
        cx.spawn_in(window, async move |view, cx| {
            let job = plan.clone();
            let outcome = cx
                .background_spawn(async move { run_end(&job, &data_dir) })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.finish_end(plan, outcome, window, cx)
            });
        })
        .detach();
    }

    fn finish_end(
        &mut self,
        plan: EndPlan,
        outcome: EndOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ending.remove(&plan.id);
        let mut errors = outcome.errors;
        let env_results = outcome.envs;
        for wid in &outcome.done {
            let r = match plan.kind {
                // A plain worktree is stamped, so Archived lists it by when
                // it went (a task's record carries its own stamp).
                EndKind::Archive => self
                    .manager
                    .registry
                    .mark_archived(wid)
                    .and_then(|()| match plan.task_id {
                        None => self.manager.registry.set_archived_at(wid, Some(now_stamp())),
                        Some(_) => Ok(()),
                    })
                    .map_err(|e| e.to_string()),
                EndKind::Delete => {
                    self.manager.registry.remove(wid);
                    // A plain worktree's state folder (PR watch, audit,
                    // helper requests) goes with it: one made again under
                    // its name starts from nothing. Archive keeps it.
                    if removes_plain_state(&plan) {
                        self.forget_plain_worktree_state(wid, cx);
                    }
                    Ok(())
                }
            };
            if let Err(e) = r {
                errors.push(e);
            }
        }
        if let Err(e) = self.manager.registry.save() {
            errors.push(format!("registry: {e}"));
        }
        // Their worktrees gone, no folder trust the factory wrote for them
        // is left for whatever takes their paths next.
        if !outcome.done.is_empty() {
            self.factory_sweep_pretrust(cx);
        }
        // The task only ends once every member did; a partial failure leaves
        // it in place so the rest can be retried.
        let all_done = outcome.done.len() == plan.members.len();
        if all_done && let Some(tid) = &plan.task_id {
            let r = match plan.kind {
                // Stamped, so Archived tasks can list it by when it went.
                EndKind::Archive => archive_task_record(&mut self.task_store, tid, now_stamp()),
                EndKind::Delete => {
                    // Its PR watch state goes with it: a task recreated
                    // under the slug starts from nothing.
                    if let Some(task) = self.task_store.remove(tid) {
                        self.forget_pr_watch(&task, cx);
                    }
                    self.task_store.save().map_err(|e| e.to_string())
                }
            };
            if let Err(e) = r {
                errors.push(e);
            }
            // Deleted, its runs leave the Factory board (and the sidebar's
            // counts); archived, they stay there as history.
            self.reload_factory_board(cx);
        }
        // A stop that ran but whose record could not be closed is part of
        // the result: the record stays open on disk, offering a Stop again.
        for (key, launch, result) in env_results {
            if let Some(e) = self.env_stop_done(&key, launch, result, false, cx) {
                errors.push(e);
            }
        }
        if let Some(tid) = &plan.task_id {
            self.env_task_ended(tid);
        }
        let past = match plan.kind {
            EndKind::Archive => "archived",
            EndKind::Delete => "deleted",
        };
        let failed = !errors.is_empty();
        self.set_note_as(if errors.is_empty() {
            format!("{past} ‘{}’", plan.title)
        } else if all_done {
            format!("{past} ‘{}’ ({})", plan.title, errors.join("; "))
        } else {
            format!(
                "{} ‘{}’ failed: {}",
                plan.kind.verb().to_lowercase(),
                plan.title,
                errors.join("; ")
            )
        }, failed);
        self.refresh(window, cx);
        // An open Archived list checks what it now holds.
        self.check_restore_blocks(cx);
    }

    /// Approve hooks as they were shown (`(key, print)` each, from
    /// [`worktrees::HooksError::Untrusted`]), then retry setup. Any that
    /// changed since are asked about again.
    pub(crate) fn trust_hooks_and_run(
        &mut self,
        approvals: Vec<super::HookApproval>,
        then: AfterTrust,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hook_trust = None;
        for approval in &approvals {
            let key = &approval.key;
            if let Err(e) = HookTrust::approve_review(&self.data_dir, key, &approval.print, &approval.review) {
                self.set_error_note(format!("could not trust hooks ({key}): {e}"));
                environments::next_prompt(&mut self.hook_trust, &mut self.hook_trust_waiting);
                cx.notify();
                return;
            }
        }
        match then {
            AfterTrust::Setup { autostart, .. } => self.run_visible_setup_hooks(autostart, window, cx),
            // Approving from Start starts; it does not re-run setup.
            AfterTrust::Start { task_id, repos, redeploy, auto } => {
                self.env_start_approved(&task_id, repos, redeploy, auto, window, cx);
            }
        }
        // Scripts that changed since are asked about first; then a Start
        // waiting behind this prompt.
        environments::next_prompt(&mut self.hook_trust, &mut self.hook_trust_waiting);
        cx.notify();
    }

    /// The approval prompt was answered Don't run (or dismissed): nothing
    /// runs, and a task waiting to start its environments starts none.
    pub(crate) fn decline_hooks(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.hook_trust.take() else {
            return;
        };
        match prompt.then {
            AfterTrust::Setup { .. } => {
                self.set_error_note("setup skipped: hooks not approved".into());
            }
            AfterTrust::Start { .. } => {
                self.set_error_note("start skipped: scripts not approved".into());
            }
        }
        environments::next_prompt(&mut self.hook_trust, &mut self.hook_trust_waiting);
        cx.notify();
    }
}

/// Whether ending `plan` removes its plain worktree's state folder (audit,
/// PR watch, helper requests): only a Delete of a plain worktree; an
/// archived one keeps it for its restore, and a task's lives under
/// `tasks/`.
pub(crate) fn removes_plain_state(plan: &EndPlan) -> bool {
    plan.kind == EndKind::Delete && plan.task_id.is_none()
}

/// Remove plain worktree `id`'s state folder; one already gone is fine.
pub(crate) fn remove_worktree_state(data_dir: &Path, id: &str) -> std::io::Result<()> {
    match std::fs::remove_dir_all(::oo_hub::worktree_state_dir(data_dir, id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The `oo` scope whose tokens and requests end with `plan`: its task's
/// id, or a plain worktree's own scope.
pub(crate) fn ended_oo_scope(plan: &EndPlan) -> String {
    match &plan.task_id {
        Some(tid) => tid.clone(),
        None => crate::workspace::plain_scope::worktree_scope_id(&plan.id),
    }
}

/// Mark a whole task archived, recording when (`at`, in `created_at`'s
/// format), and save the store.
fn archive_task_record(store: &mut TaskStore, tid: &str, at: String) -> Result<(), String> {
    store.mark_archived(tid).map_err(|e| e.to_string())?;
    store.set_archived_at(tid, Some(at)).map_err(|e| e.to_string())?;
    store.save().map_err(|e| e.to_string())
}

/// What is at a member's worktree path.
#[derive(Debug, PartialEq, Eq)]
enum OnDisk {
    Gone,
    /// A worktree: it has its `.git` file.
    Worktree,
    /// A folder git no longer knows as a worktree, e.g. one a status watch
    /// rebuilt after the worktree was removed.
    Leftover,
}

fn on_disk(path: &Path) -> OnDisk {
    if !path.exists() {
        OnDisk::Gone
    } else if path.join(".git").exists() {
        OnDisk::Worktree
    } else {
        OnDisk::Leftover
    }
}

/// Remove a leftover member folder when it holds nothing but the app's
/// `.harness/` status folder; otherwise leave it and say why.
fn clear_leftover(path: &Path) -> Result<(), String> {
    let only_ours = std::fs::read_dir(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .all(|e| e.is_ok_and(|e| e.file_name() == ".harness"));
    if !only_ours {
        return Err(format!(
            "left {} in place: it is not a git worktree and holds other files",
            path.display()
        ));
    }
    let harness = path.join(".harness");
    if harness.exists() {
        std::fs::remove_dir_all(&harness).map_err(|e| format!("{}: {e}", harness.display()))?;
    }
    std::fs::remove_dir(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Remove a task coordinator's `.harness/status.json` (never the task
/// folder itself) and return the coordinator dir it belonged to. Both
/// folders are opened from the tasks root without following a link at the
/// task folder or `.harness`, nothing is made, and a slug that is not one
/// plain folder name clears nothing.
fn clear_coordinator_status(tasks_root: &std::path::Path, slug: &str) -> PathBuf {
    let dir = worktrees::task_coordinator_dir(tasks_root, slug);
    let removed = worktrees::open_existing_in_task_folder(tasks_root, slug, Path::new(".harness"))
        .and_then(|harness| harness.remove_file("status.json"));
    if let Err(e) = removed
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("could not clear {}: {e}", dir.join(".harness").join("status.json").display());
    }
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_a_task_clears_the_coordinator_status_but_keeps_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tasks");
        let dir = worktrees::task_coordinator_dir(&root, "ship-it");
        std::fs::create_dir_all(dir.join(".harness")).unwrap();
        std::fs::write(dir.join(".harness/status.json"), "{}").unwrap();
        std::fs::write(dir.join("brief.md"), "keep").unwrap();
        assert_eq!(clear_coordinator_status(&root, "ship-it"), dir);
        assert!(!dir.join(".harness/status.json").exists());
        assert!(dir.join("brief.md").exists(), "task folder untouched");
        // Already gone is fine.
        clear_coordinator_status(&root, "ship-it");
    }

    #[cfg(unix)]
    #[test]
    fn ending_a_task_does_not_follow_a_linked_status_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tasks");
        let dir = worktrees::task_coordinator_dir(&root, "ship-it");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(elsewhere.join("status.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join(".harness")).unwrap();
        assert_eq!(clear_coordinator_status(&root, "ship-it"), dir);
        assert!(elsewhere.join("status.json").exists(), "a linked .harness is not followed");
        assert!(dir.join(".harness").symlink_metadata().is_ok(), "the link itself is left");
    }

    #[cfg(unix)]
    #[test]
    fn ending_a_task_does_not_follow_a_linked_task_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tasks");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join(".harness")).unwrap();
        std::fs::write(elsewhere.join(".harness/status.json"), "{}").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let dir = worktrees::task_coordinator_dir(&root, "ship-it");
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        assert_eq!(clear_coordinator_status(&root, "ship-it"), dir);
        assert!(elsewhere.join(".harness/status.json").exists(), "a linked task folder is not followed");
    }

    #[test]
    fn ending_a_task_clears_nothing_for_a_slug_that_is_not_one_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tasks");
        std::fs::create_dir_all(&root).unwrap();
        let outside = tmp.path().join("x").join(".harness");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("status.json"), "{}").unwrap();
        clear_coordinator_status(&root, "../x");
        assert!(outside.join("status.json").exists());
    }

    #[test]
    fn a_member_folder_is_a_worktree_only_with_its_git_file() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        assert_eq!(on_disk(&wt), OnDisk::Gone);
        std::fs::create_dir_all(wt.join(".harness")).unwrap();
        assert_eq!(on_disk(&wt), OnDisk::Leftover);
        std::fs::write(wt.join(".git"), "gitdir: /repo/.git/worktrees/wt").unwrap();
        assert_eq!(on_disk(&wt), OnDisk::Worktree);
    }

    #[test]
    fn a_leftover_holding_only_status_files_is_removed() {
        // The folder a status watch rebuilt after git removed the worktree.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join(".harness")).unwrap();
        std::fs::write(wt.join(".harness/status.json"), "{}").unwrap();
        assert_eq!(clear_leftover(&wt), Ok(()));
        assert!(!wt.exists());
        // An empty folder goes too.
        std::fs::create_dir_all(&wt).unwrap();
        assert_eq!(clear_leftover(&wt), Ok(()));
        assert!(!wt.exists());
    }

    #[test]
    fn a_leftover_holding_other_files_is_kept_and_named() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(wt.join(".harness")).unwrap();
        std::fs::write(wt.join("notes.md"), "mine").unwrap();
        let note = clear_leftover(&wt).unwrap_err();
        assert!(note.contains("not a git worktree"), "{note}");
        assert!(note.contains(&wt.display().to_string()), "{note}");
        assert!(wt.join("notes.md").exists(), "never deletes files it did not make");
    }

    fn loss(dirty: usize, unpushed: usize) -> Loss {
        Loss {
            repo: "app".into(),
            branch: "feat/x".into(),
            dirty,
            unpushed,
        }
    }

    #[test]
    fn delete_always_asks() {
        assert!(needs_confirmation(EndKind::Delete, &[]));
        assert!(needs_confirmation(EndKind::Delete, &[loss(0, 0)]));
    }

    #[test]
    fn archive_asks_only_when_it_would_drop_uncommitted_work() {
        assert!(!needs_confirmation(EndKind::Archive, &[loss(0, 0)]));
        // Unpushed commits stay on the branch, which archive keeps.
        assert!(!needs_confirmation(EndKind::Archive, &[loss(0, 5)]));
        assert!(needs_confirmation(
            EndKind::Archive,
            &[loss(0, 0), loss(2, 0)]
        ));
    }

    #[test]
    fn the_delete_confirmation_names_the_factory_history_it_removes() {
        assert_eq!(factory_history_line(0), None);
        assert_eq!(
            factory_history_line(1).as_deref(),
            Some("Its 1 factory run and its history will be removed from Factories.")
        );
        assert_eq!(
            factory_history_line(3).as_deref(),
            Some("Its 3 factory runs and their history will be removed from Factories.")
        );
    }

    #[test]
    fn archive_instead_is_offered_only_for_deleting_a_live_task_with_runs() {
        assert!(offers_archive_instead(EndKind::Delete, 1, false));
        assert!(offers_archive_instead(EndKind::Delete, 3, false));
        // No history to keep.
        assert!(!offers_archive_instead(EndKind::Delete, 0, false));
        // Already archived: archiving again would change nothing.
        assert!(!offers_archive_instead(EndKind::Delete, 3, true));
        // Archiving already keeps it.
        assert!(!offers_archive_instead(EndKind::Archive, 3, false));
    }

    /// A repo whose committed hooks list `setup` and `teardown` scripts, with
    /// nothing approved yet.
    fn untrusted_repo(setup: bool, teardown: bool) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        let hooks = repo.join(".openorchestra");
        std::fs::create_dir_all(hooks.join("scripts")).unwrap();
        let list = |on: bool, name: &str| {
            if on {
                format!("[\"scripts/{name}\"]")
            } else {
                "[]".into()
            }
        };
        std::fs::write(
            hooks.join("hooks.toml"),
            format!(
                "[setup]\nscripts = {}\n\n[teardown]\nscripts = {}\n",
                list(setup, "setup.sh"),
                list(teardown, "teardown.sh")
            ),
        )
        .unwrap();
        std::fs::write(hooks.join("scripts/setup.sh"), "echo up\n").unwrap();
        std::fs::write(hooks.join("scripts/teardown.sh"), "echo down\n").unwrap();
        (tmp, repo, data)
    }

    /// Untrusted setup-only hooks have no teardown to skip, so ending a
    /// worktree must not warn about one.
    #[test]
    fn untrusted_setup_only_hooks_skip_nothing_at_teardown() {
        let (_tmp, repo, data) = untrusted_repo(true, false);
        assert!(matches!(teardown_hooks(&repo, &data, "repo"), Ok(None)));
    }

    #[test]
    fn untrusted_teardown_scripts_are_reported_as_skipped() {
        let (_tmp, repo, data) = untrusted_repo(true, true);
        let err = teardown_hooks(&repo, &data, "repo").unwrap_err();
        assert_eq!(err, "repo: teardown skipped (hooks not trusted)");
    }

    #[test]
    fn trusted_teardown_scripts_load() {
        let (_tmp, repo, data) = untrusted_repo(false, true);
        HookTrust::trust(&data, &repo).unwrap();
        let (cfg, bytes) = teardown_hooks(&repo, &data, "repo")
            .unwrap()
            .expect("teardown to run");
        assert_eq!(cfg.teardown.len(), 1);
        assert!(bytes.get(&cfg.teardown[0]).is_some(), "the approved bytes come with it");
    }

    /// The losses a real worktree reports: uncommitted files and commits that
    /// exist only on its branch.
    #[test]
    fn losses_count_dirty_files_and_commits_on_no_remote() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(repo)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        git(&["switch", "-qc", "feat/x"]);
        std::fs::write(repo.join("b"), "2").unwrap();
        git(&["add", "b"]);
        git(&["commit", "-qm", "work"]);
        std::fs::write(repo.join("c"), "3").unwrap();

        let m = EndingMember {
            worktree_id: "app/x".into(),
            repo: "app".into(),
            repo_root: repo.to_path_buf(),
            path: repo.to_path_buf(),
            branch: "feat/x".into(),
            task_slug: "x".into(),
            task_id: None,
            fallback_ref: "main".into(),
        };
        let l = measure_losses(&[m]);
        assert_eq!(
            l,
            vec![Loss {
                repo: "app".into(),
                branch: "feat/x".into(),
                dirty: 1,
                unpushed: 1
            }]
        );
    }

    fn record(id: &str) -> worktrees::Task {
        worktrees::Task {
            id: id.into(),
            name: id.into(),
            slug: id.into(),
            home_repo: "app".into(),
            members: Vec::new(),
            agent_kind: AgentKind::default(),
            created_at: "100".into(),
            archived: false,
            archived_at: None,
        }
    }

    /// Archiving a whole task records when, in `created_at`'s format, and
    /// keeps it on disk.
    #[test]
    fn archive_stamps_archived_at() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tasks.json");
        let mut store = TaskStore::new_at(&path);
        store.add(record("ship-it")).unwrap();
        archive_task_record(&mut store, "ship-it", "1764000000".into()).unwrap();
        let t = store.get("ship-it").unwrap();
        assert!(t.archived);
        assert_eq!(t.archived_at.as_deref(), Some("1764000000"));
        let saved = TaskStore::load(&path).unwrap();
        assert_eq!(saved.get("ship-it").unwrap().archived_at.as_deref(), Some("1764000000"));
        assert!(archive_task_record(&mut store, "gone", "1".into()).is_err());
    }

    /// A git repo at `repo` with `main` and a `feat/x` branch, and a runner
    /// for more git in it.
    fn repo_with_branch(repo: &Path) -> impl Fn(&[&str]) + '_ {
        let git = move |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(repo)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        git(&["branch", "feat/x"]);
        git
    }

    fn archived_member(repo: &Path, path: PathBuf) -> EndingMember {
        EndingMember {
            worktree_id: "app/x".into(),
            repo: "app".into(),
            repo_root: repo.to_path_buf(),
            path,
            branch: "feat/x".into(),
            task_slug: "x".into(),
            task_id: Some("x".into()),
            fallback_ref: "main".into(),
        }
    }

    fn delete_plan(member: EndingMember) -> EndPlan {
        EndPlan {
            kind: EndKind::Delete,
            id: "x".into(),
            task_id: Some("x".into()),
            title: "x".into(),
            member_paths: vec![("app".into(), member.path.clone())],
            members: vec![member],
            home_worktree: None,
            task_slug: Some("x".into()),
            task_archived: true,
            envs: Vec::new(),
        }
    }

    /// Deleting an archived task (its folder already gone) removes its
    /// branch and lets go of the member.
    #[test]
    fn deleting_an_archived_task_deletes_its_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let _git = repo_with_branch(&repo);
        let data_dir = tmp.path().join("data");
        let plan = delete_plan(archived_member(&repo, tmp.path().join("wt-gone")));
        let out = run_end(&plan, &data_dir);
        assert_eq!(out.done, vec!["app/x".to_string()], "{:?}", out.errors);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        let git = GitWorktrees::new(SystemRunner);
        assert!(!git.local_branch_exists(&repo, "feat/x"));
    }

    /// An archived task whose branch is gone too (the one Restore can't
    /// bring back) still deletes: there is nothing left to remove.
    #[test]
    fn deleting_an_archived_task_whose_branch_is_gone_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = repo_with_branch(&repo);
        git(&["branch", "-D", "feat/x"]);
        let data_dir = tmp.path().join("data");
        let plan = delete_plan(archived_member(&repo, tmp.path().join("wt-gone")));
        let out = run_end(&plan, &data_dir);
        assert_eq!(out.done, vec!["app/x".to_string()], "{:?}", out.errors);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
    }
    /// Archiving or deleting revokes the `oo` scope its agents hold: a
    /// task's id, or a plain worktree's own scope.
    #[test]
    fn ending_revokes_the_task_or_the_plain_worktrees_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let task = delete_plan(archived_member(tmp.path(), tmp.path().join("wt")));
        assert_eq!(ended_oo_scope(&task), "x");
        for kind in [EndKind::Archive, EndKind::Delete] {
            let plain = EndPlan {
                kind,
                id: "app/x".into(),
                task_id: None,
                task_slug: None,
                ..delete_plan(archived_member(tmp.path(), tmp.path().join("wt")))
            };
            assert_eq!(ended_oo_scope(&plain), "worktree:app/x");
        }
    }
    /// Deleting a plain worktree removes its state folder; archiving keeps
    /// it, and a task's delete has none.
    #[test]
    fn deleting_a_plain_worktree_removes_its_state_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let base = delete_plan(archived_member(tmp.path(), tmp.path().join("wt")));
        let plain = |kind| EndPlan {
            kind,
            id: "app/x".into(),
            task_id: None,
            task_slug: None,
            ..base.clone()
        };
        assert!(removes_plain_state(&plain(EndKind::Delete)));
        assert!(!removes_plain_state(&plain(EndKind::Archive)));
        assert!(!removes_plain_state(&base));

        let data = tmp.path().join("data");
        let dir = ::oo_hub::worktree_state_dir(&data, "app/x");
        std::fs::create_dir_all(dir.join("helpers")).unwrap();
        std::fs::write(dir.join("audit.jsonl"), "{}\n").unwrap();
        std::fs::write(dir.join("helpers").join("r.md"), "x").unwrap();
        let other = ::oo_hub::worktree_state_dir(&data, "app/y");
        std::fs::create_dir_all(&other).unwrap();
        remove_worktree_state(&data, "app/x").unwrap();
        assert!(!dir.exists());
        assert!(other.exists(), "only its own folder goes");
        // Already gone: fine.
        remove_worktree_state(&data, "app/x").unwrap();
    }
}

/// Teardown runs the bytes that were approved, from copies only the app
/// writes, however the scripts change after their check.
#[cfg(all(test, unix))]
mod teardown_copy_tests {
    use super::*;
    use std::sync::Mutex;
    use worktrees::CommandOutput;

    /// Records each command line, and the bytes of the script it runs
    /// (the line's last quoted word), instead of running it.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, Vec<u8>)>>);

    impl CommandRunner for Recorder {
        fn run(&self, _cwd: Option<&Path>, _program: &str, args: &[&str]) -> std::io::Result<CommandOutput> {
            let line = args.join(" ");
            let script = line.trim_end().trim_end_matches('\'').rsplit('\'').next().unwrap_or("").to_string();
            let bytes = std::fs::read(&script).unwrap_or_default();
            self.0.lock().unwrap().push((line, bytes));
            Ok(CommandOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        }
    }

    fn plan(slug: Option<&str>, members: Vec<EndingMember>) -> EndPlan {
        EndPlan {
            kind: EndKind::Archive,
            id: slug.unwrap_or("app/fix").into(),
            task_id: slug.map(str::to_string),
            title: "t".into(),
            members,
            home_worktree: None,
            task_slug: slug.map(str::to_string),
            member_paths: Vec::new(),
            task_archived: false,
            envs: Vec::new(),
        }
    }

    #[test]
    fn a_task_teardown_runs_the_approved_bytes_after_an_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let folder = worktrees::task_coordinator_dir(&data.join("tasks"), "t");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("teardown.sh"), "echo approved").unwrap();
        let Err(HooksError::Untrusted { key, print, .. }) = TaskHooks::load_trusted(data, "t") else {
            panic!("expected an approval request");
        };
        HookTrust::approve(data, &key, &print).unwrap();

        let copies = teardown_copies_dir(data, &plan(Some("t"), Vec::new())).unwrap();
        assert!(!copies.starts_with(&folder));
        let recorder = Recorder::default();
        assert!(run_task_teardown(&recorder, data, "t", &copies.join("task"), &[]).is_empty());
        {
            let runs = recorder.0.lock().unwrap();
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].1, b"echo approved", "{}", runs[0].0);
            assert!(!runs[0].0.contains(&*folder.join("teardown.sh").to_string_lossy()));
        }

        // Changed after approval: skipped and asked about again, never run.
        std::fs::write(folder.join("teardown.sh"), "echo edited").unwrap();
        let recorder = Recorder::default();
        let errors = run_task_teardown(&recorder, data, "t", &copies.join("task"), &[]);
        assert_eq!(errors, ["task teardown skipped (not approved)"]);
        assert!(recorder.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_member_teardown_runs_its_approved_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        let scripts = worktrees::repo_scripts_dir(&repo);
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            worktrees::committed_hooks_path(&repo),
            "[teardown]\nscripts = [\"scripts/down.sh\"]\n",
        )
        .unwrap();
        std::fs::write(scripts.join("down.sh"), "echo approved").unwrap();
        HookTrust::trust(&data, &repo).unwrap();
        let member = EndingMember {
            worktree_id: "repo/fix".into(),
            repo: "repo".into(),
            repo_root: repo.clone(),
            path: tmp.path().join("wt"),
            branch: "b".into(),
            task_slug: "fix".into(),
            task_id: None,
            fallback_ref: "HEAD".into(),
        };
        let env = HookEnv {
            repo_root: repo.clone(),
            worktree: member.path.clone(),
            branch: "b".into(),
            task_slug: "fix".into(),
            task_id: None,
            home_worktree: None,
        };
        let copies = teardown_copies_dir(&data, &plan(None, vec![member.clone()])).unwrap();
        assert!(copies.starts_with(data.join("worktree-setup")));
        let recorder = Recorder::default();
        run_member_teardown(&recorder, &data, &member, &env, &copies.join("0")).unwrap();
        let runs = recorder.0.lock().unwrap();
        assert_eq!(runs[0].1, b"echo approved", "{}", runs[0].0);
        assert!(!runs[0].0.contains(&*scripts.join("down.sh").to_string_lossy()));
    }
}
