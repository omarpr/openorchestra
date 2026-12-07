//! Agent signals in, alerts out: forge and agent-status updates, the pill
//! liveness check, notifications, and jumping from an
//! alert to its agent.

use super::*;
use crate::conductor::AgentTarget;

impl HarnessWorkspace {
    pub(crate) fn apply_forge(&mut self, update: ForgeUpdate, cx: &mut Context<Self>) {
        match update.result {
            Ok(status) => {
                self.forge_status
                    .entry(update.key.repo_dir)
                    .or_default()
                    .insert(update.key.branch, status);
            }
            Err(_) => {
                if let Some(branches) = self.forge_status.get_mut(&update.key.repo_dir) {
                    branches.remove(&update.key.branch);
                }
            }
        }
        self.clear_closed_pr_news(cx);
        self.sync_pr_watch();
        cx.notify();
    }

    pub(crate) fn branch_status(&self, repo: &Path, branch: &str) -> Option<&BranchStatus> {
        self.forge_status.get(repo)?.get(branch)
    }

    pub(crate) fn sync_forge_branches(&self) {
        if let Some(poller) = &self._poller {
            poller.set_branches(self.data.forge_branches());
        }
        self.sync_pr_watch();
    }

    pub(crate) fn refresh_forge_repo(&mut self, repo: &Path) {
        if let Some(poller) = &self._poller {
            if let Some(branches) = self.forge_status.get_mut(repo) {
                for status in branches.values_mut() {
                    status.checks.clear();
                }
            }
            poller.refresh_repo(repo);
        }
    }

    /// Drop active statuses left by a tab whose agent process exited.
    pub(crate) fn reconcile_agent_liveness(&mut self, cx: &mut Context<Self>) {
        if self.liveness_pending {
            return;
        }
        let mut dead = Vec::new();
        let mut candidates = Vec::new();
        for target in self.conductor.active_targets() {
            let Some(key) = self.pane_key_for_path(&target.root) else {
                dead.push(target.clone());
                continue;
            };
            if !self.has_tmux && let Some(tab_id) = target.tab_id
                && self.agent_tab(&target.root, tab_id).is_none_or(|tab| {
                    matches!(&tab.content, TabContent::Terminal(pane) if pane.read(cx).direct_agent_exited())
                })
            {
                dead.push(target.clone());
                continue;
            }
            candidates.push((target.clone(), key));
        }
        if dead.is_empty() && candidates.is_empty() {
            return;
        }
        self.liveness_pending = true;
        let has_tmux = self.has_tmux;
        cx.spawn(async move |view, cx| {
            let dead = cx
                .background_spawn(async move {
                    dead.extend(dead_agents(candidates, has_tmux));
                    dead
                })
                .await;
            let _ = view.update(cx, |ws, cx| {
                ws.liveness_pending = false;
                if dead.is_empty() {
                    return;
                }
                for target in dead {
                    if matches!(
                        ws.conductor.state(&target),
                        Some(AgentState::Running | AgentState::Waiting)
                    ) {
                        ws.stop_agent(&target);
                    }
                }
                ws.remote_refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn stop_agent(&mut self, target: &AgentTarget) {
        self.conductor.stopped(target);
        self.refresh_agent_status(&target.root);
    }

    /// Recount `root`'s agent status from the conductor, leaving out the
    /// tabs of finished factory attempts: an agent sitting at its prompt
    /// after its stage is done is not the task waiting on you.
    pub(crate) fn refresh_agent_status(&mut self, root: &Path) {
        let state = self
            .conductor
            .root_state_where(root, |t| !self.factory_finished_tab(root, t.tab_id));
        self.agent_status.insert(root.to_path_buf(), state);
    }

    /// What the indicator for `root` shows: the agent [`Self::agent_status`]
    /// stands for, with what it is doing. Leaves out the same tabs.
    pub(crate) fn agent_look(&self, root: &Path) -> crate::conductor::Look {
        self.conductor
            .root_look_where(root, |t| !self.factory_finished_tab(root, t.tab_id))
    }

    /// The pane key for a main checkout, worktree, or task coordinator.
    fn pane_key_for_path(&self, path: &Path) -> Option<String> {
        for repo in &self.data.repos {
            if repo.repo_root == path {
                return Some(format!("main:{}", repo.name));
            }
            if let Some(w) = repo.worktrees.iter().find(|w| w.path == path) {
                return Some(match &w.task_id {
                    Some(tid) => a2a_broker::task_member_pane_key(tid, &w.id),
                    None => w.id.clone(),
                });
            }
        }
        if let Some(task) = self.coordinator_task_for_path(path) {
            return Some(a2a_broker::coordinator_pane_key(&task.id));
        }
        for task in self.task_store.active() {
            for m in &task.members {
                if m.path == path {
                    return Some(a2a_broker::task_member_pane_key(&task.id, &m.worktree_id));
                }
            }
        }
        None
    }

    fn agent_tab(&self, root: &Path, tab_id: u64) -> Option<&Tab> {
        let key = self.pane_key_for_path(root)?;
        self.panes
            .get(&key)?
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id && tab.agent.is_some())
    }

    /// Without tmux: whether agent tab `tab_id` under `root` still runs its
    /// agent.
    pub(crate) fn direct_agent_alive(&self, root: &Path, tab_id: u64, cx: &App) -> bool {
        self.agent_tab(root, tab_id).is_some_and(|tab| {
            matches!(&tab.content, TabContent::Terminal(pane) if !pane.read(cx).direct_agent_exited())
        })
    }

    /// The agent of tab `tab_id` under `root`, if it is an agent tab. An
    /// evicted pane may still have live tmux tabs in its persisted record.
    fn agent_tab_kind(&self, root: &Path, tab_id: u64) -> Option<AgentKind> {
        let key = self.pane_key_for_path(root)?;
        if let Some(pane) = self.panes.get(&key) {
            return pane
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| tab.agent.clone());
        }
        if !self.has_tmux {
            return None;
        }
        self.panes_state
            .worktrees
            .get(&key)?
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                crate::panes_state::TabRecordKind::Agent(kind) => Some(kind.clone()),
                _ => None,
            })
    }

    pub(crate) fn selected_agent(&self) -> Option<(AgentTarget, &AgentKind)> {
        let active = self.resolve()?;
        let tab = self.panes.get(&active.key)?.active_tab()?;
        Some((
            AgentTarget::new(&active.path, Some(tab.id)),
            tab.agent.as_ref()?,
        ))
    }

    pub(crate) fn dismiss_selected_agent(&mut self) {
        if let Some((target, kind)) = self.selected_agent() {
            let target = self.agent_selection_target(target, kind);
            self.conductor.dismiss(&target);
        }
    }

    /// Agent tabs of `kind` currently open under `root`.
    fn agent_tabs_of_kind(&self, root: &Path, kind: &AgentKind) -> usize {
        let Some(key) = self.pane_key_for_path(root) else {
            return 0;
        };
        self.panes
            .get(&key)
            .map(|pane| {
                pane.tabs
                    .iter()
                    .filter(|tab| tab.agent.as_ref() == Some(kind))
                    .count()
            })
            .unwrap_or(0)
    }

    /// The state of the agent in tab `tab_id` under `root`, when it has
    /// reported one. Per tab, so two agents in the same task or project each
    /// show their own state. Resolved the same way as the selected tab's.
    pub(crate) fn agent_tab_state(
        &self,
        root: &Path,
        tab_id: u64,
        kind: &AgentKind,
    ) -> Option<AgentState> {
        let target = self.agent_selection_target(AgentTarget::new(root, Some(tab_id)), kind);
        self.conductor.state(&target)
    }

    /// What a tab's spinner shows, and the caption for it ("Editing
    /// main.rs").
    pub(crate) fn agent_tab_look(
        &self,
        root: &Path,
        tab_id: u64,
        kind: &AgentKind,
    ) -> (crate::conductor::Look, Option<String>) {
        let target = self.agent_selection_target(AgentTarget::new(root, Some(tab_id)), kind);
        (
            self.conductor.look(&target),
            self.conductor.activity_text(&target).map(str::to_owned),
        )
    }

    /// The conductor record for the selected tab. A legacy untagged record is
    /// used only when this tab is the only one of its kind: otherwise a tab
    /// that has not reported yet would dismiss a sibling's wait.
    pub(crate) fn agent_selection_target(
        &self,
        target: AgentTarget,
        kind: &AgentKind,
    ) -> AgentTarget {
        let sole = self.agent_tabs_of_kind(&target.root, kind) <= 1;
        self.conductor.selection_target(target, kind, sole)
    }

    /// Fold one raw sample into the current worktree list, producing the
    /// snapshot the sidebar band draws. Attribution is by tmux session prefix;
    /// main checkouts are first-class attributables alongside worktrees, so
    /// their sessions land in a row too rather than vanishing from the total.
    pub(crate) fn apply_resource(
        &mut self,
        raw: crate::resource_monitor::RawSample,
        cx: &mut Context<Self>,
    ) {
        use crate::resource_monitor::Attributable;
        let mut attributables: Vec<Attributable> = Vec::new();
        for repo in &self.data.repos {
            let main_key = format!("main:{}", repo.name);
            attributables.push(Attributable {
                label: format!("{} · main", repo.name),
                session_prefix: crate::tmux::session_prefix(&main_key),
            });
            for w in &repo.worktrees {
                let prefix = w
                    .task_id
                    .as_ref()
                    .map(|tid| {
                        crate::tmux::session_prefix(&a2a_broker::task_member_pane_key(tid, &w.id))
                    })
                    .unwrap_or_else(|| crate::tmux::session_prefix(&w.id));
                attributables.push(Attributable {
                    label: w.name.clone(),
                    session_prefix: prefix,
                });
            }
        }
        // Coordinators run in the task folder, not a worktree, so no repo
        // above covers their sessions.
        for task in self
            .task_store
            .active()
            .filter(|t| super::super::coordinator::has_coordinator(t))
        {
            attributables.push(Attributable {
                label: format!("{} · coordinator", task.name),
                session_prefix: crate::tmux::session_prefix(&a2a_broker::coordinator_pane_key(
                    &task.id,
                )),
            });
        }
        let snapshot = crate::resource_monitor::aggregate(
            &raw.procs,
            raw.app_pid,
            &raw.session_panes,
            &attributables,
        );
        self.resource_history.push(snapshot.total);
        self.resource = Some(snapshot);
        cx.notify();
    }

    pub(crate) fn apply_agent(
        &mut self,
        mut signal: AgentSignal,
        window_active: bool,
        cx: &mut Context<Self>,
    ) {
        // A status file names the transcript; it is kept, and later read,
        // only when it is in that agent's own transcript folders.
        signal.session_file = signal
            .session_file
            .take()
            .and_then(|file| own_transcript(&signal.kind, &file));
        if let Some(id) = signal.tab_id {
            let tab_kind = self.agent_tab_kind(&signal.worktree_root, id);
            if !tab_owns_signal(tab_kind.as_ref(), &signal.kind) {
                if let Some(kind) = tab_kind {
                    log::info!(
                        "ignoring a {} status for {} tab {id}: written by something running in it",
                        signal.kind,
                        kind
                    );
                }
                return;
            }
        } else if signal.state == AgentState::Unknown {
            let target = AgentTarget::new(&signal.worktree_root, None);
            self.stop_agent(&target);
            // The phone cache is one entry per root and kind. Clearing it is
            // right when this legacy signal is that kind's only tab. A sibling
            // tab of the same kind shares the entry, so its last state stays.
            if self.agent_tabs_of_kind(&signal.worktree_root, &signal.kind) <= 1 {
                self.remote.record_signal(
                    &signal.worktree_root,
                    signal.kind.as_str(),
                    AgentState::Unknown,
                    None,
                );
                self.remote_refresh(cx);
            }
            cx.notify();
            return;
        }
        let target = AgentTarget::new(&signal.worktree_root, signal.tab_id);
        let tool = signal.tool.as_ref().map(|t| t.name.clone());
        self.remote.record_signal(
            &signal.worktree_root,
            signal.kind.as_str(),
            signal.state,
            tool,
        );

        if let Some(session) = &signal.session_file {
            self.remote
                .record_session(&signal.worktree_root, signal.kind.as_str(), session);
        }

        // Record the session file the moment an adapter reports one: it is the
        // harvesting hook M7 reads, and pi only learns it after startup.
        if let (Some(session), Some(id)) = (
            &signal.session_file,
            self.worktree_id_for_path(&signal.worktree_root),
        ) {
            let changed = self
                .manager
                .registry
                .get(&id)
                .is_none_or(|e| e.session_file.as_deref() != Some(session.as_path()));
            if changed {
                let _ = self
                    .manager
                    .registry
                    .set_session_file(&id, Some(session.clone()));
                let _ = self.manager.registry.save();
            }
        }

        let fidelity = self.fidelity_for_kind(&signal.kind);
        let (worktree, repo, id) = self.alert_target(&signal.worktree_root);
        let label = super::ui::conductor::conductor_label(&worktree, &repo);
        let now = std::time::Instant::now();
        let previous = self.conductor.observe(
            &target,
            signal.kind.clone(),
            signal.state,
            signal.reason,
            signal.session_file.clone(),
            signal.tool.clone(),
            label.clone(),
            now,
        );
        self.refresh_agent_status(&target.root);

        let alert = if previous != Some(signal.state) && signal.should_notify(fidelity) {
            Some(crate::notifier::AgentAlert::NeedsAttention)
        } else if signal.should_notify_finished(previous, fidelity)
            && !self.factory_active_owns_tab(&target.root, target.tab_id)
        {
            Some(crate::notifier::AgentAlert::Finished)
        } else {
            None
        };
        if let Some(alert) = alert {
            use crate::notifier::AgentAlert;
            let agent = agent_display(&signal.kind);
            let nav = alert_nav_id(&id, &signal.kind, target.tab_id);
            let (text, bow) = match alert {
                AgentAlert::NeedsAttention => (format!("{agent} needs your attention!"), false),
                AgentAlert::Finished => (format!("{agent} finished. Your turn"), true),
            };
            self.conductor
                .announce(&target, label, text, nav.clone(), bow, now);
            // A different tab in the same worktree or an inactive app window
            // can still need a native notification.
            // A maximized tools panel omits the center pane, and the Factory
            // view or the Workflows page covers it, so the selected agent tab
            // is not on screen even though it is the active tab.
            let center_visible =
                !(self.prefs.diff_open && self.tools_maximized) && !self.center_covered();
            let visible = window_active
                && center_visible
                && self.selected_agent().is_some_and(|(selected, kind)| {
                    selected.root == target.root
                        && kind == &signal.kind
                        && target.tab_id.is_none_or(|id| selected.tab_id == Some(id))
                });
            if !visible {
                crate::notifier::notify_agent(
                    &agent,
                    &worktree,
                    &repo,
                    &nav,
                    alert,
                    &self.prefs.notify_sound,
                );
            }
        }
        self.remote_refresh(cx);
        cx.notify();
    }

    /// Act on a notification click: select the worktree the alert was about
    /// and bring its agent tab to the front.
    ///
    /// A task's worktree is selected as that task with the member focused —
    /// the same thing clicking it in the sidebar does. The legacy
    /// `Selection::Worktree` the handler used before resolved to the worktree
    /// but not to its task, and the pane kept whatever tab was last active,
    /// so "View" often landed on a shell instead of the agent asking for you.
    pub(crate) fn navigate_to_alert(
        &mut self,
        nav: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut parts = nav.split(ALERT_AGENT_SEP);
        let target = parts.next().unwrap_or_default();
        let agent = parts.next();
        let tab_id = parts.next().and_then(|id| id.parse::<u64>().ok());
        let sel = if let Some(repo) = target.strip_prefix(MAIN_NAV_PREFIX) {
            Selection::Main(repo.to_string())
        } else {
            let task_id = self
                .data
                .repos
                .iter()
                .flat_map(|r| r.worktrees.iter())
                .find(|w| w.id == target)
                .and_then(|w| w.task_id.clone());
            match task_id {
                Some(task_id) => Selection::Task {
                    task_id,
                    member_id: Some(target.to_string()),
                },
                // A coordinator alert carries its task id: land on the task
                // itself, which is the coordinator.
                None if self.task_store.get(target).is_some() => Selection::Task {
                    task_id: target.to_string(),
                    member_id: None,
                },
                None => Selection::Worktree(target.to_string()),
            }
        };
        // A member (or plain worktree) whose PR has news gets its card
        // opened too.
        let card = news_card_for(&sel, |scope, wt| self.pr_news_of_task(scope, wt).is_some());
        self.select(sel, window, cx);
        self.focus_agent_tab(agent, tab_id, window, cx);
        if card.is_some() {
            self.pr_news_card = card;
            cx.notify();
        }
    }

    /// Make an agent tab active in the selected worktree's pane: the one
    /// running `kind` when there is one, else the first agent tab. A worktree
    /// with no agent tab is left on whatever it shows.
    fn focus_agent_tab(
        &mut self,
        kind: Option<&str>,
        tab_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.resolve().map(|r| r.key) else {
            return;
        };
        let Some(pane) = self.panes.get_mut(&key) else {
            return;
        };
        let pick = tab_id
            .and_then(|id| pane.tabs.iter().find(|t| t.id == id && t.agent.is_some()))
            .or_else(|| {
                kind.and_then(|k| {
                    pane.tabs
                        .iter()
                        .find(|t| t.agent.as_ref().is_some_and(|a| a.as_str() == k))
                })
            })
            .or_else(|| pane.tabs.iter().find(|t| t.agent.is_some()))
            .map(|t| t.id);
        if let Some(id) = pick {
            pane.active = id;
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    /// Who an alert is about: `(label, repo, navigation id)`.
    ///
    /// The registry only holds worktrees, so an agent running in a project's
    /// *main checkout* used to resolve to nothing: the banner read
    /// "sample-repo () is waiting on you" (directory name, empty repo) and
    /// its View button carried an empty id that navigated nowhere. A main
    /// checkout is now named "main" in its project and navigates via a
    /// `main:<repo>` id, which the View handler maps to `Selection::Main`.
    pub(crate) fn alert_target(&self, path: &Path) -> (String, String, String) {
        if let Some(e) = self
            .manager
            .registry
            .entries()
            .iter()
            .find(|e| e.path == path)
        {
            return (e.name.clone(), e.repo.clone(), e.id.clone());
        }
        if let Some(r) = self.data.repos.iter().find(|r| r.repo_root == path) {
            return (
                "main".to_string(),
                r.name.clone(),
                format!("{MAIN_NAV_PREFIX}{}", r.name),
            );
        }
        if let Some(task) = self.coordinator_task_for_path(path) {
            return (
                format!("{} · coordinator", task.name),
                String::new(),
                task.id.clone(),
            );
        }
        (
            crate::notifier::label_for("", path),
            String::new(),
            String::new(),
        )
    }

    /// The active task whose coordinator runs in `path`, if any.
    pub(crate) fn coordinator_task_for_path(&self, path: &Path) -> Option<&worktrees::Task> {
        let tasks_root = self.data_dir.join("tasks");
        self.task_store.active().find(|t| {
            super::super::coordinator::has_coordinator(t)
                && worktrees::task_coordinator_dir(&tasks_root, &t.slug) == path
        })
    }

    /// Resolve a worktree path back to its registry id.
    pub(crate) fn worktree_id_for_path(&self, path: &Path) -> Option<String> {
        self.manager
            .registry
            .entries()
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.id.clone())
    }

    // ---- selection resolution (None when no project is open) -------------
}

/// The `pid` an agent stamped into its status file, if present.
/// `None` when the file is missing/malformed or the writer didn't record one —
/// callers treat that as "can't verify" and leave the pill alone.
fn status_pid(target: &AgentTarget) -> Option<u32> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Probe {
        pid: Option<u32>,
        tab_id: Option<u64>,
    }
    let bytes = agent_runtime::read_status_file(&target.root, target.tab_id)?;
    let probe = serde_json::from_slice::<Probe>(&bytes).ok()?;
    probe.pid.filter(|_| probe.tab_id == target.tab_id)
}

/// Whether a process with this pid currently exists. `kill(pid, 0)` sends no
/// signal; it just probes existence — 0 means alive, `ESRCH` means gone. Agents
/// run as us, so `EPERM` (exists, other user) can't arise here.
pub(crate) fn pid_alive(pid: u32) -> bool {
    // os_compat: kill(pid, 0) on Unix, OpenProcess + exit code on Windows.
    os_compat::process::is_alive(pid)
}

/// Which of `candidates` (root, tmux session prefix) no longer have a live
/// agent behind their running/waiting pill. Blocking: run off-thread.
fn dead_agents(candidates: Vec<(AgentTarget, String)>, has_tmux: bool) -> Vec<AgentTarget> {
    // Second liveness signal, for the common case where the status writer
    // stamps no pid (Claude Code and friends): is an actual agent process
    // still alive in the worktree's tmux session? A session that has fallen
    // back to a bare shell (`exec $SHELL`) leaves the last "waiting"/"running"
    // in status.json forever — this is what clears those stale pills. Empty
    // `procs` means `ps` failed; skip the tmux path rather than clear on no
    // evidence.
    let procs = if has_tmux {
        process_snapshot()
    } else {
        Vec::new()
    };
    // `None` is a failed listing, not "no panes". A candidate with no status
    // pid is left alone in that case, the same as when `ps` itself failed.
    let panes = if has_tmux && !procs.is_empty() {
        crate::tmux::list_session_panes().ok()
    } else {
        Some(Vec::new())
    };
    candidates
        .into_iter()
        .filter(|(target, key)| agent_gone(target, key, &procs, panes.as_deref()) == Some(true))
        .map(|(target, _)| target)
        .collect()
}

/// Whether `target`'s agent (pane key `key`) is gone: `Some(true)` gone,
/// `Some(false)` alive, `None` no evidence either way. `procs` empty or
/// `panes` `None` means that listing failed.
fn agent_gone(
    target: &AgentTarget,
    key: &str,
    procs: &[crate::resource_monitor::ProcInfo],
    panes: Option<&[(String, u32)]>,
) -> Option<bool> {
    // Strongest signal: a stamped pid. Live is authoritative; gone is dead.
    if let Some(pid) = status_pid(target) {
        return Some(!pid_alive(pid));
    }
    if procs.is_empty() {
        return None;
    }
    let panes = panes?;
    let prefix = crate::tmux::session_prefix(key);
    let session_name = target.tab_id.map(|id| crate::tmux::session_name(key, id));
    let pane_pids: Vec<u32> = panes
        .iter()
        .filter(|(session, _)| match &session_name {
            Some(name) => session == name,
            None => session
                .strip_prefix(&prefix)
                .is_some_and(|suffix| suffix.parse::<u64>().is_ok()),
        })
        .map(|(_, pid)| *pid)
        .collect();
    // Either no live session, or the session is now just a shell.
    Some(!crate::resource_monitor::agent_running_in(procs, &pane_pids))
}

/// Whether the agent in tmux tab `target` (pane key `key`) is still
/// running, for the factory before it types into the tab: `Some(true)`
/// alive, `Some(false)` gone (the tab may be a bare shell now), `None` no
/// evidence. The same evidence as [`dead_agents`]. Blocking: run off-thread.
pub(crate) fn tmux_agent_alive(target: &AgentTarget, key: &str) -> Option<bool> {
    let procs = process_snapshot();
    let panes = if procs.is_empty() {
        None
    } else {
        crate::tmux::list_session_panes().ok()
    };
    agent_gone(target, key, &procs, panes.as_deref()).map(|gone| !gone)
}

/// Every process's pid, parent and command, for agent-liveness checks.
/// Empty on any error — callers treat that as "no evidence" and don't act on it.
#[cfg(not(windows))]
fn process_snapshot() -> Vec<crate::resource_monitor::ProcInfo> {
    crate::resource_monitor::parse_ps(&ps_snapshot())
}

/// Windows has no `ps -o`: the snapshot comes from sysinfo. An agent started
/// from Git Bash can have a dead parent (the MSYS fork that ran it exited),
/// so a session's job members hang back on its pane, as Ports does.
#[cfg(windows)]
fn process_snapshot() -> Vec<crate::resource_monitor::ProcInfo> {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let mut procs: Vec<_> = sys
        .processes()
        .iter()
        .map(|(pid, p)| {
            let parent = p.parent().map(|pp| pp.as_u32()).filter(|&pp| pp != 0);
            crate::resource_monitor::proc_info(pid.as_u32(), parent, &p.name().to_string_lossy())
        })
        .collect();
    for (pane, members) in crate::tmux::session_jobs() {
        crate::ports::adopt_orphans(procs.iter_mut().map(|p| (p.pid, &mut p.parent)), pane, &members);
    }
    procs
}

/// A `pid ppid comm` snapshot of every process.
#[cfg(not(windows))]
fn ps_snapshot() -> String {
    os_compat::process::command("ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Separates a notification's navigation target from the agent that raised
/// it. Not `#`: the notifier already uses that to make request ids unique.
pub(crate) const ALERT_AGENT_SEP: char = '|';

/// The navigation id holds the worktree, agent kind and optional exact tab.
pub(crate) fn alert_nav_id(target: &str, kind: &AgentKind, tab_id: Option<u64>) -> String {
    if target.is_empty() {
        return String::new();
    }
    match tab_id {
        Some(id) => format!(
            "{target}{ALERT_AGENT_SEP}{}{ALERT_AGENT_SEP}{id}",
            kind.as_str()
        ),
        None => format!("{target}{ALERT_AGENT_SEP}{}", kind.as_str()),
    }
}

/// Whether a status for a tab of `tab` (None: not an agent tab) is that
/// tab's agent's. Every agent stamps its own kind, so another kind came from
/// something running inside the tab, such as a test suite whose shims inherit
/// the tab's HARNESS_* variables or a second agent CLI the agent started; its
/// state isn't the tab's and must not be announced under the tab.
fn tab_owns_signal(tab: Option<&AgentKind>, signal: &AgentKind) -> bool {
    tab == Some(signal)
}

/// The folders where `kind` keeps its own transcripts, from the agent's
/// own setting (in this process's environment `env`, or the login shell's,
/// `login`) or its default under each home folder (`HOME`, `USERPROFILE`). None for a kind whose folders aren't known here:
/// nothing in the app reads those kinds' transcripts.
fn transcript_roots(
    kind: &AgentKind,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    login: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    // Both: on Windows a `HOME` (Git Bash's, say) can differ from
    // `USERPROFILE`, and agents differ in which one they read.
    let homes: Vec<PathBuf> = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(|name| env(name).filter(|h| !h.is_empty()).map(PathBuf::from))
        .collect();
    let (setting, sub, default): (&str, &str, &[&str]) = match kind {
        AgentKind::ClaudeCode => ("CLAUDE_CONFIG_DIR", "projects", &[".claude", "projects"]),
        AgentKind::Codex => ("CODEX_HOME", "sessions", &[".codex", "sessions"]),
        AgentKind::Pi => ("PI_CODING_AGENT_DIR", "sessions", &[".pi", "agent", "sessions"]),
        AgentKind::Grok => ("GROK_HOME", "sessions", &[".grok", "sessions"]),
        _ => return Vec::new(),
    };
    // The app's own setting and the login shell's: the shell inherits the
    // app's environment, but its rc files can set another, and the agents
    // start in it.
    let set = [env(setting), login(setting)]
        .into_iter()
        .flatten()
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(sub));
    let defaults = homes
        .into_iter()
        .map(|h| default.iter().fold(h, |p, part| p.join(part)));
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in set.into_iter().chain(defaults).filter(|root| root.is_absolute()) {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// `path`, resolved, when it is a transcript in one of `kind`'s own
/// transcript folders ([`transcript_roots`]); otherwise `None`. The path
/// must already sit under a folder as written (no `..`) before anything on
/// disk is looked at, and must still be inside one once links are resolved.
/// Grok keeps several logs per session; only its `updates.jsonl` (the
/// session's own record, not the model's input in `chat_history.jsonl`) is
/// one.
pub(crate) fn own_transcript_in(
    kind: &AgentKind,
    path: &Path,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    login: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    use std::path::Component;
    let plain = path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if !plain {
        return None;
    }
    let roots: Vec<PathBuf> = transcript_roots(kind, env, login)
        .into_iter()
        .flat_map(|root| {
            let resolved = root.canonicalize().ok();
            std::iter::once(root).chain(resolved)
        })
        .collect();
    if !roots.iter().any(|root| path.starts_with(root)) {
        return None;
    }
    let file = path.canonicalize().ok()?;
    if *kind == AgentKind::Grok && file.file_name() != Some(std::ffi::OsStr::new("updates.jsonl")) {
        return None;
    }
    roots
        .iter()
        .any(|root| file.starts_with(root) && file != *root)
        .then_some(file)
}

/// [`own_transcript_in`] with this process's environment and the login
/// shell's (`login_env`: an app started from Finder lacks what the shell
/// sets, and the agents start in that shell).
pub(crate) fn own_transcript(kind: &AgentKind, path: &Path) -> Option<PathBuf> {
    own_transcript_in(kind, path, &|name| std::env::var_os(name), &crate::login_env::login_shell_var)
}

/// The PR-news card a notification click opens with selection `sel`: a
/// task member's, or a project's plain worktree's (under its scope), when
/// `has_news(scope, worktree id)`.
fn news_card_for(sel: &Selection, has_news: impl Fn(&str, &str) -> bool) -> Option<(String, String)> {
    let (scope, worktree_id) = match sel {
        Selection::Task {
            task_id,
            member_id: Some(member),
        } => (task_id.clone(), member.clone()),
        Selection::Worktree(id) => (crate::workspace::plain_scope::worktree_scope_id(id), id.clone()),
        _ => return None,
    };
    has_news(&scope, &worktree_id).then_some((scope, worktree_id))
}

#[cfg(test)]
mod news_card_tests {
    use super::{Selection, news_card_for};

    #[test]
    fn a_pr_news_click_opens_the_card_of_a_task_member_or_a_plain_worktree() {
        let news = |scope: &str, wt: &str| {
            (scope == "fix" && wt == "app/a") || (scope == "worktree:app/x" && wt == "app/x")
        };
        let member = Selection::Task {
            task_id: "fix".into(),
            member_id: Some("app/a".into()),
        };
        assert_eq!(news_card_for(&member, news), Some(("fix".into(), "app/a".into())));
        let plain = Selection::Worktree("app/x".into());
        assert_eq!(
            news_card_for(&plain, news),
            Some(("worktree:app/x".into(), "app/x".into()))
        );
        // Nothing pending, the coordinator, or a main checkout: no card.
        assert_eq!(news_card_for(&Selection::Worktree("app/y".into()), news), None);
        let coordinator = Selection::Task {
            task_id: "fix".into(),
            member_id: None,
        };
        assert_eq!(news_card_for(&coordinator, news), None);
        assert_eq!(news_card_for(&Selection::Main("app".into()), news), None);
    }
}

#[cfg(test)]
mod tab_signal_tests {
    use super::tab_owns_signal;
    use agent_runtime::AgentKind;

    #[test]
    fn only_the_tabs_own_agent_drives_it() {
        assert!(tab_owns_signal(Some(&AgentKind::Codex), &AgentKind::Codex));
        let custom = AgentKind::Other("aider".into());
        assert!(tab_owns_signal(Some(&custom), &AgentKind::Other("aider".into())));
        // pi's and Grok's test shims in a Codex tab, and a tab that is gone
        // or not an agent's.
        assert!(!tab_owns_signal(Some(&AgentKind::Codex), &AgentKind::Pi));
        assert!(!tab_owns_signal(Some(&AgentKind::Codex), &AgentKind::Grok));
        assert!(!tab_owns_signal(None, &AgentKind::Codex));
    }
}

#[cfg(test)]
mod own_transcript_tests {
    use super::own_transcript_in;
    use agent_runtime::AgentKind;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn file(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
        path.canonicalize().unwrap()
    }

    #[test]
    fn only_a_transcript_in_the_agents_own_folders_is_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let env = |name: &str| (name == "HOME").then(|| OsString::from(home.as_os_str()));
        let claude = file(&home.join(".claude/projects/-w/a.jsonl"));
        let codex = file(&home.join(".codex/sessions/2026/01/02/rollout-1.jsonl"));
        let pi = file(&home.join(".pi/agent/sessions/--w--/s.jsonl"));
        let elsewhere = file(&tmp.path().join("elsewhere/a.jsonl"));

        let own = |kind: &AgentKind, p: &Path| own_transcript_in(kind, p, &env, &|_| None);
        assert_eq!(own(&AgentKind::ClaudeCode, &claude), Some(claude.clone()));
        assert_eq!(own(&AgentKind::Codex, &codex), Some(codex.clone()));
        assert_eq!(own(&AgentKind::Pi, &pi), Some(pi.clone()));

        // Another kind's folder, a file elsewhere, a missing file, and a
        // kind with no known folder.
        assert_eq!(own(&AgentKind::ClaudeCode, &codex), None);
        assert_eq!(own(&AgentKind::Codex, &claude), None);
        assert_eq!(own(&AgentKind::ClaudeCode, &elsewhere), None);
        assert_eq!(own(&AgentKind::ClaudeCode, &claude.with_file_name("b.jsonl")), None);
        assert_eq!(own(&AgentKind::Grok, &claude), None);
        assert_eq!(own(&AgentKind::Other("x".into()), &claude), None);

        // A way out of the folder by `..` or by a link is still outside.
        let dotdot = home.join(".claude/projects/../../elsewhere/a.jsonl");
        assert_eq!(own(&AgentKind::ClaudeCode, &dotdot), None);
        #[cfg(unix)]
        {
            let link = home.join(".claude/projects/-w/link.jsonl");
            std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
            assert_eq!(own(&AgentKind::ClaudeCode, &link), None);
        }
        // A relative path is never one.
        assert_eq!(own(&AgentKind::ClaudeCode, Path::new("a.jsonl")), None);
    }

    #[test]
    fn a_configured_agent_folder_counts_as_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let set = tmp.path().join("set");
        let env = |name: &str| match name {
            "HOME" => Some(OsString::from(home.as_os_str())),
            "CLAUDE_CONFIG_DIR" => Some(set.join("claude").into_os_string()),
            "CODEX_HOME" => Some(set.join("codex").into_os_string()),
            "PI_CODING_AGENT_DIR" => Some(set.join("pi").into_os_string()),
            _ => None,
        };
        let claude = file(&set.join("claude/projects/-w/a.jsonl"));
        let codex = file(&set.join("codex/sessions/r.jsonl.zst"));
        let pi = file(&set.join("pi/sessions/s.jsonl"));
        let default = file(&home.join(".claude/projects/-w/a.jsonl"));
        let own = |kind: &AgentKind, p: &Path| own_transcript_in(kind, p, &env, &|_| None);
        assert_eq!(own(&AgentKind::ClaudeCode, &claude), Some(claude.clone()));
        assert_eq!(own(&AgentKind::Codex, &codex), Some(codex.clone()));
        assert_eq!(own(&AgentKind::Pi, &pi), Some(pi.clone()));
        assert_eq!(own(&AgentKind::ClaudeCode, &default), Some(default.clone()));
        assert_eq!(own(&AgentKind::Pi, &claude), None);
    }

    #[test]
    fn an_agent_folder_set_in_the_login_shell_counts_as_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let set = tmp.path().join("set");
        let mine = tmp.path().join("mine");
        // The app has its own Codex setting; the shell's rc files set
        // another, and the agents start in the shell.
        let app = |name: &str| match name {
            "HOME" => Some(OsString::from(home.as_os_str())),
            "CODEX_HOME" => Some(mine.clone().into_os_string()),
            _ => None,
        };
        let login = |name: &str| match name {
            "CODEX_HOME" => Some(set.join("codex").into_os_string()),
            "CLAUDE_CONFIG_DIR" => Some(set.join("claude").into_os_string()),
            _ => None,
        };
        let codex = file(&set.join("codex/sessions/r.jsonl"));
        let claude = file(&set.join("claude/projects/-w/a.jsonl"));
        let own_codex = file(&mine.join("sessions/o.jsonl"));
        let own = |kind: &AgentKind, p: &Path| own_transcript_in(kind, p, &app, &login);
        assert_eq!(own(&AgentKind::Codex, &codex), Some(codex.clone()));
        assert_eq!(own(&AgentKind::ClaudeCode, &claude), Some(claude.clone()));
        assert_eq!(own(&AgentKind::Codex, &own_codex), Some(own_codex.clone()));
        assert_eq!(own(&AgentKind::Pi, &codex), None);
    }

    #[test]
    fn only_grok_session_updates_in_grok_folders_count() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let set = tmp.path().join("grok-home");
        let env = |name: &str| match name {
            "HOME" => Some(OsString::from(home.as_os_str())),
            "GROK_HOME" => Some(set.clone().into_os_string()),
            _ => None,
        };
        let own = |p: &Path| own_transcript_in(&AgentKind::Grok, p, &env, &|_| None);
        let session = |root: &Path| root.join("sessions").join("%2Fw").join("01a2-id");
        let default = file(&session(&home.join(".grok")).join("updates.jsonl"));
        let configured = file(&session(&set).join("updates.jsonl"));
        assert_eq!(own(&default), Some(default.clone()));
        assert_eq!(own(&configured), Some(configured.clone()));

        // The model's input log and other files beside it are not the
        // transcript; nor is an updates.jsonl outside Grok's folders, one
        // reached by `..`, or a link named updates.jsonl that leads out.
        let history = file(&session(&home.join(".grok")).join("chat_history.jsonl"));
        assert_eq!(own(&history), None);
        let elsewhere = file(&tmp.path().join("elsewhere/updates.jsonl"));
        assert_eq!(own(&elsewhere), None);
        let dotdot = home.join(".grok/sessions/../../elsewhere/updates.jsonl");
        assert_eq!(own(&dotdot), None);
        #[cfg(unix)]
        {
            let dir = session(&home.join(".grok")).with_file_name("02b3-id");
            std::fs::create_dir_all(&dir).unwrap();
            let link = dir.join("updates.jsonl");
            std::os::unix::fs::symlink(&history, &link).unwrap();
            assert_eq!(own(&link), None);
        }
        // Grok's folders are Grok's alone.
        assert_eq!(own_transcript_in(&AgentKind::ClaudeCode, &default, &env, &|_| None), None);
    }

    #[test]
    fn the_default_folders_under_both_home_folders_count() {
        // Windows: `HOME` (Git Bash's, say) and `USERPROFILE` can differ.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let profile = tmp.path().join("profile");
        let env = |name: &str| match name {
            "HOME" => Some(OsString::from(home.as_os_str())),
            "USERPROFILE" => Some(OsString::from(profile.as_os_str())),
            _ => None,
        };
        let under_home = file(&home.join(".codex/sessions/a.jsonl"));
        let under_profile = file(&profile.join(".codex/sessions/b.jsonl"));
        let own = |p: &Path| own_transcript_in(&AgentKind::Codex, p, &env, &|_| None);
        assert_eq!(own(&under_home), Some(under_home.clone()));
        assert_eq!(own(&under_profile), Some(under_profile.clone()));
    }
}

#[cfg(test)]
mod alert_nav_tests {
    use super::{ALERT_AGENT_SEP, alert_nav_id};
    use agent_runtime::AgentKind;

    #[test]
    fn a_nav_id_carries_the_target_and_the_agent_and_splits_back() {
        let id = alert_nav_id("wt-42", &AgentKind::ClaudeCode, None);
        let (target, agent) = id.split_once(ALERT_AGENT_SEP).unwrap();
        assert_eq!(target, "wt-42");
        assert_eq!(agent, AgentKind::ClaudeCode.as_str());
        // The notifier makes request ids unique with `#<nanos>` and strips
        // from the first `#`; the separator must survive that.
        assert!(!id.contains('#'));
    }

    #[test]
    fn nothing_to_navigate_to_stays_empty() {
        assert_eq!(alert_nav_id("", &AgentKind::Pi, Some(7)), "");
    }

    #[test]
    fn sibling_codex_tabs_have_distinct_navigation_ids() {
        assert_eq!(
            alert_nav_id("main:app", &AgentKind::Codex, Some(7)),
            "main:app|codex|7"
        );
        assert_eq!(
            alert_nav_id("main:app", &AgentKind::Codex, Some(8)),
            "main:app|codex|8"
        );
    }
}
