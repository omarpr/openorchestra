//! The center tab strip: opening, closing, moving and focusing tabs, and
//! persisting/restoring them (with their tmux sessions) across restarts.

use super::*;

impl HarnessWorkspace {
    /// Open a new tab in the active worktree's set and focus it.
    pub(crate) fn open_tab(&mut self, kind: TabKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.resolve() else { return };
        // One launch path for agents, wherever the tab goes.
        if let TabKind::Agent(agent) = kind {
            if self
                .open_agent_tab_with(r, agent, None, true, None, window, cx)
                .is_some()
            {
                self.focus_active_pane(window, cx);
            }
            return;
        }
        // `main` is a read-only checkout with no agent (D8).
        // D8 revised (July 22, 2026): agents may run on main too — it is the
        // user's repo and their call. Worktrees remain the *recommended*
        // isolation, and the chat pane stays worktree-only (it is pi's RPC
        // surface, wired to a worktree session).
        if matches!(kind, TabKind::Chat) && r.agent_kind.is_none() {
            self.set_note("agent chat needs a worktree".to_string());
            cx.notify();
            return;
        }

        // A blank page, after the active tab, with the address bar focused.
        if kind == TabKind::Browser {
            self.open_browser_tab(None, window, cx);
            return;
        }

        if kind == TabKind::ReviewOverview {
            self.tools_maximized = false;
            if let Some(pane) = self.panes.get_mut(&r.key)
                && let Some(tab) = pane
                    .tabs
                    .iter()
                    .find(|t| matches!(t.content, TabContent::ReviewOverview(_)))
            {
                pane.active = tab.id;
                self.focus_active_pane(window, cx);
                cx.notify();
                return;
            }
        }

        let tab_id = self.next_tab_id();

        let (content, title) = match kind {
            TabKind::Shell => {
                let session = self.has_tmux.then(|| {
                    let name = crate::tmux::session_name(&r.key, tab_id);
                    // Plus the zsh hook that logs commands for the phone's
                    // conversation view.
                    let mut env = self.pane_env(&r);
                    env.extend(self.remote.shell_env(&name));
                    crate::terminal_pane::TerminalSession {
                        name,
                        attach_only: false,
                        env,
                    }
                });
                (
                    TabContent::Terminal(
                        cx.new(|cx| TerminalPane::new(r.path.clone(), None, session, window, cx)),
                    ),
                    "❯_ shell".to_string(),
                )
            }
            // Handled above (`open_agent_tab_with`).
            TabKind::Agent(_) => return,
            // Nothing to construct: the surface reads state the view already
            // holds, so the tab is a marker saying where to draw it.
            TabKind::Diff => (TabContent::Diff, "⑂ diff".to_string()),
            TabKind::ReviewOverview => (
                TabContent::ReviewOverview(OverviewTab::default()),
                "Review Overview".to_string(),
            ),
            TabKind::Editor => {
                // One per worktree: a second ⌘E switches to the existing tab.
                if let Some(pane) = self.panes.get_mut(&r.key)
                    && let Some(existing) = pane
                        .tabs
                        .iter()
                        .find(|t| matches!(t.content, TabContent::Editor(_)))
                {
                    pane.active = existing.id;
                    self.focus_active_pane(window, cx);
                    cx.notify();
                    return;
                }
                let Some(ws) = self.ensure_ide_workspace(window, cx) else {
                    self.set_error_note("could not open the editor for this worktree".to_string());
                    cx.notify();
                    return;
                };
                (TabContent::Editor(ws), "{ } editor".to_string())
            }
            // Handled above (`open_browser_tab`).
            TabKind::Browser => return,
            TabKind::Chat => {
                let path = r.path.clone();
                (
                    TabContent::Chat(cx.new(|cx| crate::chat_pane::ChatPane::new(path, cx))),
                    "◆ chat".to_string(),
                )
            }
        };

        // Create the pane if it does not exist yet. This was `if let Some`,
        // and the else case silently dropped the tab — including a fully
        // constructed zed Workspace, whose own diagnostics all read healthy
        // because the entity *was* healthy right up until it was released.
        // Every state probe passed while the screen showed nothing.
        self.attach_tab(
            &r.key,
            Tab {
                id: tab_id,
                title,
                content,
                agent: None,
            },
        );
        self.focus_active_pane(window, cx);
        self.save_panes(cx);
        if kind == TabKind::ReviewOverview {
            self.run_review_overview(cx);
        }
        cx.notify();
    }

    pub(crate) fn open_review_chat(
        &mut self,
        review: ReviewFollowup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = review.cli.agent_kind() else {
            return;
        };
        let Some(r) = self.resolve() else { return };
        if self
            .open_agent_tab_with(r, kind, Some(FirstTurn::Review(review)), true, None, window, cx)
            .is_some()
        {
            self.focus_active_pane(window, cx);
        }
    }

    /// Open a `kind` agent tab in `target`'s pane set, its CLI started with
    /// `first` as the first user turn, and return the tab's id.
    ///
    /// `target` need not be selected: a factory stage opens its tab from a
    /// background tick while the user is elsewhere. The selection, focus and
    /// the pane's active tab stay where they are, even in the selected pane,
    /// where a new visible tab would leave the keyboard on a hidden one. Only
    /// a pane with no active tab shows it. A pane set that is not live yet is
    /// built first, as selecting it would build it. `title` names the tab
    /// for good; without one it is named for the agent's command.
    pub(crate) fn open_agent_tab_at(
        &mut self,
        target: Resolved,
        kind: AgentKind,
        first: Option<FirstTurn>,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.open_agent_tab_with(target, kind, first, false, title, window, cx)
    }

    /// [`Self::open_agent_tab_at`] with any first turn: every agent tab is
    /// launched here. `activate` makes the new tab the pane's active tab, for
    /// a tab the user asked for. Focus is the caller's too: a tab the user
    /// asked for takes it, a background one does not. A `title` stays the
    /// tab's title; without one the tab is named for the agent's command
    /// once it is resolved.
    #[allow(clippy::too_many_arguments)]
    fn open_agent_tab_with(
        &mut self,
        r: Resolved,
        agent: AgentKind,
        first: Option<FirstTurn>,
        activate: bool,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let selected = self.resolve().is_some_and(|s| s.key == r.key);
        // A bare tab in a pane set that is not live would replace that
        // worktree's saved tabs at the next save (see `open_browser_tab_in`),
        // so the set is restored first.
        if !selected
            && !self.panes.contains_key(&r.key)
            && !self.make_pane_live_unselected(&r, window, cx)
        {
            return None;
        }
        // Factory stages and review chats get no `oo` identity (read before
        // the brief replaces `first`).
        let no_oo = crate::workspace::oo_hub::first_turn_excludes_oo(first.as_ref());
        // The task's main agent starts on the brief, once: the first one
        // launched there after New Task takes it.
        let brief_for = match first {
            Some(_) => None,
            None => self.take_pending_brief(&r, &agent),
        };
        let first = match &brief_for {
            Some((_, brief)) => Some(FirstTurn::Brief(brief.clone())),
            None => first,
        };
        let brief_task = brief_for.map(|(tid, _)| tid);
        let tab_id = self.next_tab_id();
        let prep = self.prepare_agent_launch(&agent, &r, tab_id);
        // A task agent's `oo` identity, minted for this tab: on the tmux
        // session, or, with no tmux, on the agent's own command line.
        // A helper carries the identity minted for it (`Role::Helper`).
        let oo_env = match &first {
            Some(FirstTurn::Helper(helper)) => self.oo_helper_tab_opening(tab_id, helper),
            _ => self.oo_launch_env(&r, tab_id, no_oo),
        };
        let (oo_session_env, oo_command_env) =
            crate::workspace::oo_hub::place_oo_env(self.has_tmux, oo_env);
        let session = self
            .has_tmux
            .then(|| crate::terminal_pane::TerminalSession {
                name: crate::tmux::session_name(&r.key, tab_id),
                attach_only: false,
                env: {
                    let mut env = self.pane_env(&r);
                    env.extend(oo_session_env);
                    env
                },
            });
        let label = agent.as_str().to_string();
        let term_pane = cx.new(|cx| {
            TerminalPane::new_pending(
                r.path.clone(),
                label.clone(),
                session.as_ref().map(|s| s.name.clone()),
                window,
                cx,
            )
        });
        let activate = shows_new_tab(activate, self.panes.get(&r.key));
        let fixed_title = title.is_some();
        self.attach_tab_with(
            &r.key,
            Tab {
                id: tab_id,
                title: title.unwrap_or(label),
                content: TabContent::Terminal(term_pane),
                agent: Some(agent.clone()),
            },
            activate,
        );
        // The transcript on record is an earlier session's, not this tab's.
        self.remote.forget_session(&r.path, agent.as_str());
        self.save_panes(cx);
        self.pending_agent_launches.insert(tab_id);
        let key = r.key.clone();
        let session_name = session.as_ref().map(|session| session.name.clone());
        cx.spawn_in(window, async move |view, cx| {
            let resolved = cx
                .background_executor()
                .spawn(async move { prep.resolve(first) })
                .await;
            let launch = view
                .update_in(cx, |ws, window, cx| {
                    if let Some(note) = &resolved.link_refused {
                        ws.factory_stage_link_refused(&key, tab_id, note, window, cx);
                        return None;
                    }
                    if resolved.review_cli_missing {
                        ws.abandon_missing_review_cli(
                            &key,
                            tab_id,
                            &resolved.kind_label,
                            window,
                            cx,
                        );
                        return None;
                    }
                    // A helper with no CLI to start: no shell instead (the
                    // caller must not hear it joined).
                    if resolved.command.is_none() && ws.oo_helper_waiting(tab_id) {
                        let why = format!("{} is not installed", resolved.kind_label);
                        ws.oo_helper_failed(&key, tab_id, &why, window, cx);
                        return None;
                    }
                    // No CLI to start on it (a shell opens instead): the
                    // next agent launched there takes the brief.
                    if resolved.command.is_none()
                        && let Some(tid) = &brief_task
                    {
                        ws.brief_pending.insert(tid.clone());
                    }
                    let mut command = resolved.command;
                    match command.as_mut() {
                        Some(cmd) => cmd.env.extend(oo_command_env),
                        // No agent reads the `oo` credential minted for it.
                        None => ws.oo_launch_unused(tab_id),
                    }
                    let tab = ws
                        .panes
                        .get_mut(&key)
                        .and_then(|pane| pane.tabs.iter_mut().find(|t| t.id == tab_id))
                        .filter(|tab| matches!(tab.content, TabContent::Terminal(_)));
                    let Some(tab) = tab else {
                        // Closed while its command resolved: nothing starts
                        // on the brief here, so the next agent launched takes it.
                        if let Some(tid) = &brief_task {
                            ws.brief_pending.insert(tid.clone());
                        }
                        return None;
                    };
                    let TabContent::Terminal(term_pane) = &tab.content else {
                        return None;
                    };
                    let term_pane = term_pane.clone();
                    let label = command
                        .as_ref()
                        .map(|c| c.label.clone())
                        .unwrap_or_else(|| "shell".to_string());
                    if !fixed_title && tab.title != label {
                        tab.title = label;
                        ws.save_panes(cx);
                    }
                    let launch =
                        term_pane.update(cx, |pane, cx| pane.launch(command, session, window, cx));
                    cx.notify();
                    Some(launch)
                })
                .ok()
                .flatten();
            let started = match launch {
                Some(launch) => launch.await,
                None => false,
            };
            if started && let Some(name) = session_name {
                // A spawned client can still be creating its detached session.
                cx.background_executor()
                    .spawn(async move { crate::tmux::wait_for_session(&name) })
                    .await;
            }
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.pending_agent_launches.remove(&tab_id);
                if started {
                    ws.flush_a2a_inbox_for_pane(&key, cx);
                    ws.oo_agent_opened(&key, tab_id);
                } else {
                    // Its launch line never ran: nothing read the `oo`
                    // credential minted for it.
                    ws.oo_launch_unused(tab_id);
                }
                // A helper's hub thread hears how its launch went.
                ws.oo_helper_launched(&key, tab_id, started, window, cx);
                let active = ws.resolve().map(|r| r.key).unwrap_or_default();
                ws.evict_stale_panes(&active, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        Some(tab_id)
    }

    /// Build the pane set of `target`, which is not selected, exactly as
    /// selecting it would ([`Self::make_pane_live`]), and leave the
    /// selection and focus as they were. Returns whether the set is live.
    ///
    /// The restore path reads the selection throughout (`open_tab`,
    /// `restore_terminal_tab`, the editor workspace), so `target` stands in
    /// as the selection while it runs and nothing is drawn in between. The
    /// stand-in must resolve to `target`'s pane, or the tabs would land in
    /// the wrong set with the wrong cwd. Nothing is evicted here: the pane on
    /// screen is not the one being built, and the launch evicts once its tab
    /// has started.
    fn make_pane_live_unselected(
        &mut self,
        target: &Resolved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stand_in = selection_for_pane_key(&target.key);
        if self.resolve_selection(&stand_in).map(|r| r.key).as_deref() != Some(target.key.as_str())
        {
            log::warn!(
                "no selection resolves to pane {}; agent tab not opened",
                target.key
            );
            return false;
        }
        let focused = window.focused(cx);
        let selection = std::mem::replace(&mut self.selection, stand_in);
        self.make_pane_live(target, window, cx);
        self.selection = selection;
        // Restoring a pane focuses its active tab; the user is elsewhere.
        if window.focused(cx) != focused {
            match &focused {
                Some(handle) => window.focus(handle, cx),
                None => window.blur(cx),
            }
        }
        self.panes.contains_key(&target.key)
    }

    /// The user tried to edit a diff line. A diff is a picture of a change, not
    /// the file, so the only useful response is to take them somewhere they can
    /// actually type — open (or focus) that file as a harness tab.
    pub(crate) fn request_edit(
        &mut self,
        file: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A deleted file has nothing on disk to open. Say so rather than
        // raising a question whose every answer fails.
        if self
            .diff
            .files
            .iter()
            .any(|f| f.path == file && f.change == Change::Deleted)
        {
            self.set_note(format!("{file} is deleted in this branch"));
            cx.notify();
            return;
        }
        self.open_in_editor(file, line, window, cx);
    }

    /// Open `file` at `line` via the service Workspace; the item-sync path
    /// promotes it to a harness file tab.
    pub(crate) fn open_in_editor(
        &mut self,
        file: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_hooks_edit(window, cx);
        self.edit_prompt = None;
        let Some(r) = self.resolve() else { return };
        // A task's diff keys files `repo/path`: open it in its member's
        // worktree. Anything else is relative to the editor root, never
        // `r.path`: for a coordinator that is the task folder, which holds
        // the A2A bearer-key scripts and is no project to root an editor in.
        let (root, rel) = match self
            .unified_diff
            .files
            .iter()
            .find(|f| format!("{}/{}", f.repo, f.file.path) == file)
        {
            Some(f) => (f.worktree.clone(), f.file.path.clone()),
            None => (r.editor_path.clone(), file),
        };
        self.open_workspace_file(&root, &rel, line, window, cx);
    }

    pub(crate) fn open_workspace_file(
        &mut self,
        root: &Path,
        relative: &str,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hosted) = self.ensure_service_workspace(window, cx) else {
            self.set_error_note("could not open an editor".to_string());
            cx.notify();
            return;
        };
        crate::workspace_host::open_file_at(&hosted, root, relative, line, false, window, cx);
        cx.notify();
    }

    /// Move a tab within its own pane set, then persist the new order.
    /// The pinned Factory tab stays first ([`PaneSet::dropped_order`]).
    ///
    /// Sorts the existing tabs rather than rebuilding them, so the live
    /// entities — a pty and the process on the other end of it — travel with
    /// their tab instead of being dropped and respawned.
    pub(crate) fn move_tab(&mut self, key: &str, dragged: u64, onto: u64, cx: &App) {
        let Some(pane) = self.panes.get_mut(key) else {
            return;
        };
        let ids: Vec<u64> = pane.tabs.iter().map(|t| t.id).collect();
        let order = pane.dropped_order(dragged, onto);
        if order == ids {
            return;
        }
        pane.tabs
            .sort_by_key(|t| order.iter().position(|i| *i == t.id).unwrap_or(usize::MAX));
        self.save_panes(cx);
    }

    /// Close a tab, dropping whatever it held — a terminal's pty and its
    /// process, a chat's `pi --mode rpc` sidecar, or a service-Workspace item.
    /// Close a tab from the UI. Closing a task pane's agent tab stops one of
    /// the task's agents, so it asks first; everything else closes directly.
    /// The pinned Factory tab never closes (its ×-less face, ⌘W).
    pub(crate) fn request_close_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.resolve() else { return };
        if self.panes.get(&r.key).is_some_and(|p| closes_pinned(p, id)) {
            return;
        }
        let agent_label = self
            .panes
            .get(&r.key)
            .and_then(|p| p.tabs.iter().find(|t| t.id == id))
            .filter(|t| t.agent.is_some())
            .map(|t| t.title.clone());
        let task_member = a2a_broker::parse_task_member_pane_key(&r.key)
            .map(|(tid, member)| (tid.to_string(), member.to_string()));
        let (Some(label), Some((tid, member))) = (agent_label, task_member) else {
            self.close_tab(id, window, cx);
            return;
        };
        let task_name = self
            .task_store
            .get(&tid)
            .map(|t| t.name.clone())
            .unwrap_or(tid);
        let who = if member == a2a_broker::COORDINATOR_TENANT {
            "coordinator".to_string()
        } else {
            member.split('/').next().unwrap_or(&member).to_string()
        };
        let message = format!("Stop the {who} agent for {task_name}?");
        let detail = format!(
            "This ends the {label} session. Its row shows STOPPED; click that to restart it where it left off."
        );
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &message,
            Some(&detail),
            &["Stop agent", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |ws, cx| {
            if answer.await.ok() == Some(0) {
                let _ = ws.update_in(cx, |ws, window, cx| ws.close_tab(id, window, cx));
            }
        })
        .detach();
    }

    /// **Close finished tabs** in the `✓ N finished` chip's menu: close every
    /// tab folded into the chip, as each one's × would. They are stage agent
    /// tabs, and in a task member pane × asks before stopping an agent; one
    /// question covers them all here, where a prompt per tab would stack.
    pub(crate) fn close_folded_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.resolve() else { return };
        let key = r.key.clone();
        let ids: Vec<u64> = self.folded_tabs_here().into_iter().map(|(id, _)| id).collect();
        if ids.is_empty() {
            return;
        }
        let Some((tid, _)) = a2a_broker::parse_task_member_pane_key(&key) else {
            self.close_folded_tabs_now(&key, &ids, window, cx);
            return;
        };
        let task_name = self
            .task_store
            .get(tid)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| tid.to_string());
        let (message, detail) = match ids.len() {
            1 => (
                format!("Close the finished stage tab of {task_name}?"),
                "This ends its agent session. The run keeps its record of the stage.",
            ),
            n => (
                format!("Close the {n} finished stage tabs of {task_name}?"),
                "This ends their agent sessions. The run keeps its record of each stage.",
            ),
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &message,
            Some(detail),
            &[if ids.len() == 1 { "Close tab" } else { "Close tabs" }, "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |ws, cx| {
            if answer.await.ok() == Some(0) {
                let _ = ws.update_in(cx, |ws, window, cx| {
                    ws.close_folded_tabs_now(&key, &ids, window, cx)
                });
            }
        })
        .detach();
    }

    /// Close those of `ids` still folded in pane `key`, while it is the pane
    /// on screen: one whose run was retried since is no longer finished, and
    /// stays. The tabs go at once; their tmux sessions end on a background
    /// thread, as each kill may wait on tmux up to its timeout.
    fn close_folded_tabs_now(
        &mut self,
        key: &str,
        ids: &[u64],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.resolve().map(|r| r.key).as_deref() != Some(key) {
            return;
        }
        let still: Vec<u64> = self
            .folded_tabs_here()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| ids.contains(id))
            .collect();
        let mut later = Vec::new();
        for id in still {
            self.close_tab_with(id, Some(&mut later), window, cx);
        }
        if !later.is_empty() {
            cx.background_spawn(async move {
                for ended in later {
                    ended.finish();
                }
            })
            .detach();
        }
    }

    pub(crate) fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_with(id, None, window, cx);
    }

    /// [`Self::close_tab`], ending the tab's tmux session now, or with
    /// `later`, leaving it there for the caller to end off the UI thread.
    fn close_tab_with(
        &mut self,
        id: u64,
        later: Option<&mut Vec<EndSession>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_context_menu = None;
        let Some(r) = self.resolve() else { return };
        let key = r.key.clone();
        if self.panes.get(&key).is_some_and(|p| closes_pinned(p, id)) {
            return;
        }
        let file_item = self.panes.get(&key).and_then(|p| {
            p.tabs
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| match &t.content {
                    TabContent::File { item_id, .. } => Some(*item_id),
                    _ => None,
                })
        });
        if let Some(item_id) = file_item
            && let Some(hosted) = self.service_workspaces.get(&key).cloned()
        {
            // ItemRemoved sync removes the harness tab; avoid double-remove.
            hosted.update(cx, |ws, cx| {
                for pane in ws.panes() {
                    let has = pane.read(cx).items().any(|i| i.item_id() == item_id);
                    if has {
                        pane.update(cx, |pane, cx| {
                            pane.close_item_by_id(
                                item_id,
                                workspace::SaveIntent::Close,
                                window,
                                cx,
                            )
                            .detach_and_log_err(cx);
                        });
                        break;
                    }
                }
            });
            return;
        }
        // Is the tab being closed an agent tab? If so, killing its session ends
        // that agent, and a dead agent never writes the resolving "idle" — so its
        // pill would stay stuck on WAITING/RUNNING forever. Clear it here.
        let closed_agent = self
            .panes
            .get(&key)
            .and_then(|p| p.tabs.iter().find(|t| t.id == id))
            .and_then(|t| t.agent.clone());
        let was_agent = closed_agent.is_some();
        // Only a terminal tab has a tmux session; a browser tab (or any
        // other) would wait on tmux for nothing, up to its timeout.
        let terminal = self.panes.get(&key).is_some_and(|p| {
            p.tabs
                .iter()
                .any(|t| t.id == id && matches!(t.content, TabContent::Terminal(_)))
        });
        if self.has_tmux && terminal {
            // Explicit close tears the session down (only app-exit detaches).
            let ended = EndSession {
                session: crate::tmux::session_name(&key, id),
                // An agent still running until its session ends may write
                // its status again: that file goes once more after it.
                status: was_agent.then(|| (r.path.clone(), id)),
            };
            match later {
                Some(later) => later.push(ended),
                None => crate::tmux::kill_session(&ended.session),
            }
        }
        // A closed tab is never reachable from a phone again.
        self.remote_unmark(&key, Some(id));
        if let Some(a) = &closed_agent {
            // Its transcript must not resurface in the next tab of this kind.
            self.remote.forget_session(&r.path, a.as_str());
        }
        if was_agent {
            self.oo_tab_closed(id);
            self.stop_agent(&crate::conductor::AgentTarget::new(&r.path, Some(id)));
            agent_runtime::remove_status_file(&r.path, Some(id));
            if !self.panes[&key]
                .tabs
                .iter()
                .any(|tab| tab.id != id && tab.agent.is_some())
            {
                self.stop_agent(&crate::conductor::AgentTarget::new(&r.path, None));
            }
        }
        let Some(pane) = self.panes.get_mut(&key) else {
            return;
        };
        let Some(ix) = pane.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        // A closing browser tab takes its page down now, not when the
        // entity is finally released.
        if let TabContent::Browser(page) = &pane.tabs[ix].content {
            page.update(cx, |page, cx| page.set_shown(false, window, cx));
        }
        // The pane keeps its agent on record even when its last agent tab is
        // closed on purpose: a task needs every agent, so a closed one shows
        // STOPPED with a Restart like one lost to a computer restart.
        pane.remove_tab_at(ix);
        // A worktree with no tabs is a dead end; give it a shell back. One
        // left with its Factory tab shows that instead.
        if pane.tabs.is_empty() {
            self.open_tab(TabKind::Shell, window, cx); // saves panes itself
            return;
        }
        // The tab after it may be a browser tab: show its page.
        self.sync_browser_views(window, cx);
        self.focus_active_pane(window, cx);
        self.save_panes(cx);
        cx.notify();
    }

    /// Close terminal tab `tab_id` of pane `key`, which need not be the
    /// selected pane, stopping whatever runs in it. The selection stays,
    /// and focus moves only when it was in the tab closed. A
    /// pane set that is not live (evicted, or not rebuilt since a restart)
    /// has the tab's session killed and its saved record dropped, or the
    /// next restore would adopt the session again. Nothing happens for a
    /// tab that is already gone.
    pub(crate) fn close_tab_in(
        &mut self,
        key: &str,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.resolve().map(|r| r.key);
        if let Some(pane) = self.panes.get(key) {
            let Some(tab) = pane.tabs.iter().find(|t| t.id == tab_id) else {
                return;
            };
            let TabContent::Terminal(term) = &tab.content else {
                log::warn!("not closing tab {tab_id} of {key}: not a terminal");
                return;
            };
            if selected.as_deref() == Some(key) && pane.active == tab_id {
                // The tab on screen: `close_tab` shows the next one. It
                // focuses that one too, which only the closed tab's own
                // focus may become; focus elsewhere stays where it is.
                let had_focus = term.read(cx).focus_handle(cx).contains_focused(window, cx);
                let focused = window.focused(cx);
                self.close_tab(tab_id, window, cx);
                if !had_focus && window.focused(cx) != focused {
                    match &focused {
                        Some(handle) => window.focus(handle, cx),
                        None => window.blur(cx),
                    }
                }
                return;
            }
        } else if !self
            .panes_state
            .worktrees
            .get(key)
            .is_some_and(|w| w.tabs.iter().any(|t| t.id == tab_id))
        {
            return;
        }
        if self.has_tmux {
            crate::tmux::kill_session(&crate::tmux::session_name(key, tab_id));
        }
        self.remote_unmark(key, Some(tab_id));
        let path = self
            .resolve_selection(&selection_for_pane_key(key))
            .filter(|r| r.key == key)
            .map(|r| r.path);
        let agent = match self.panes.get(key) {
            Some(pane) => pane
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.agent.clone()),
            None => self.panes_state.worktrees.get(key).and_then(|w| {
                w.tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| match &t.kind {
                        crate::panes_state::TabRecordKind::Agent(kind) => Some(kind.clone()),
                        _ => None,
                    })
            }),
        };
        if agent.is_some() {
            self.oo_tab_closed(tab_id);
        }
        if let (Some(agent), Some(path)) = (&agent, &path) {
            self.remote.forget_session(path, agent.as_str());
            self.stop_agent(&crate::conductor::AgentTarget::new(path, Some(tab_id)));
            agent_runtime::remove_status_file(path, Some(tab_id));
        }
        let Some(pane) = self.panes.get_mut(key) else {
            if let Some(w) = self.panes_state.worktrees.get_mut(key) {
                w.tabs.retain(|t| t.id != tab_id);
                if w.active == Some(tab_id) {
                    w.active = w.tabs.first().map(|t| t.id);
                }
            }
            crate::panes_state::save(&self.panes_path, &mut self.panes_state);
            cx.notify();
            return;
        };
        let Some(ix) = pane.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        pane.remove_tab_at(ix);
        let emptied = pane.tabs.is_empty();
        let others_have_agent = pane.tabs.iter().any(|t| t.agent.is_some());
        if agent.is_some()
            && !others_have_agent
            && let Some(path) = &path
        {
            self.stop_agent(&crate::conductor::AgentTarget::new(path, None));
        }
        self.save_panes(cx);
        // A worktree with no tabs is a dead end. The selected one gets a
        // shell back, as `close_tab` gives it; one not on screen is dropped,
        // so selecting it builds it afresh, a shell first.
        if emptied {
            if selected.as_deref() == Some(key) {
                self.open_tab(TabKind::Shell, window, cx);
            } else {
                self.panes.remove(key);
            }
        }
        cx.notify();
    }

    /// Focus the active worktree's browser tab already showing `url`, or
    /// open a new browser tab just after the active tab (always a new, blank
    /// one for `None`). Returns the tab's id; `None` when no worktree is
    /// selected or its pane isn't live.
    pub(crate) fn open_browser_tab(
        &mut self,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let key = self.resolve()?.key;
        self.open_browser_tab_in(&key, url, BrowserOpen::ReuseSameUrl, window, cx)
    }

    /// [`Self::open_browser_tab`] in pane `key`, reusing a tab already on
    /// `url` only as `how` says: a page's new window opens beside it, in
    /// the pane that owns that page, always as a tab of its own.
    ///
    /// Only into a live pane: a pane created here would hold just this tab,
    /// and the next save would replace that worktree's saved tabs with it.
    fn open_browser_tab_in(
        &mut self,
        key: &str,
        url: Option<String>,
        how: BrowserOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        // Every way into a tab (a routed link, Ports' Open, a page's new
        // window) comes through here; WebKit refuses `0.0.0.0` and `[::]`,
        // so those load through loopback, and reuse matches what loads.
        let url = url
            .filter(|u| !u.is_empty())
            .map(|u| crate::link_routing::loopback_for_unspecified(&u));
        let records: Vec<_> = self
            .panes
            .get(key)?
            .tabs
            .iter()
            .filter_map(|t| t.record(cx))
            .collect();
        let existing = reusable_browser_tab(&records, url.as_deref(), how);
        let id = match existing {
            Some(id) => {
                if let Some(pane) = self.panes.get_mut(key) {
                    pane.active = id;
                }
                id
            }
            None => {
                let id = self.next_tab_id();
                // Made to load its page now: that load is a visit.
                let page = self.new_browser_pane(
                    key,
                    url,
                    None,
                    crate::browser_pane::PageLoad::Opened,
                    window,
                    cx,
                );
                let title = page.read(cx).label();
                self.pane_clock = self.pane_clock.wrapping_add(1);
                // Checked live above; nothing here creates a pane.
                let pane = self.panes.get_mut(key)?;
                pane.last_used = self.pane_clock;
                pane.insert_after_active(Tab {
                    id,
                    title,
                    content: TabContent::Browser(page),
                    agent: None,
                });
                self.save_panes(cx);
                id
            }
        };
        // The page shows only with the center drawn: an open into the
        // selected worktree (Ports' Open from a maximized tools panel, say)
        // restores it. A request that lands for another worktree, after the
        // user moved on, leaves the layout alone.
        if self.resolve().is_some_and(|r| r.key == key) {
            self.tools_maximized = false;
        }
        self.sync_browser_views(window, cx);
        self.focus_active_pane(window, cx);
        cx.notify();
        Some(id)
    }

    /// A browser pane for a tab in pane `key`, wired to the workspace: a
    /// changed URL or title relabels the tab at once, a changed URL also
    /// saves a moment later ([`Self::schedule_browser_save`]; a title rides
    /// along with the next save), and a page's new window opens as another
    /// browser tab in the same pane. The subscription ends when
    /// the pane is released. `load` says whether its first page view is a
    /// visit to record (`PageLoad`).
    fn new_browser_pane(
        &mut self,
        key: &str,
        url: Option<String>,
        title: Option<String>,
        load: crate::browser_pane::PageLoad,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::browser_pane::BrowserPane> {
        use crate::browser_pane::{BrowserEvent, BrowserPane};
        let history = self.browser_history.clone();
        let project = self.browser_project(key);
        let page = cx.new(|cx| {
            let mut page = BrowserPane::new(url, title, load, history, window, cx);
            page.set_project(project, cx);
            page
        });
        let key = key.to_string();
        cx.subscribe_in(&page, window, move |ws, page, event: &BrowserEvent, window, cx| {
            match event {
                BrowserEvent::UrlChanged | BrowserEvent::TitleChanged => {
                    let label = page.read(cx).label();
                    if let Some(tab) = ws.panes.get_mut(&key).and_then(|p| {
                        p.tabs
                            .iter_mut()
                            .find(|t| matches!(&t.content, TabContent::Browser(b) if b == page))
                    }) {
                        tab.title = label;
                    }
                    if event.saves() {
                        ws.schedule_browser_save(cx);
                    }
                    cx.notify();
                }
                BrowserEvent::InspectorPlaced(placement) => {
                    // The pane already updated the shared mirror; only the
                    // file is left.
                    ws.prefs.inspector_placement = *placement;
                    ws.save_prefs(cx);
                }
                BrowserEvent::NewWindow(url) => {
                    // WebKit has already declined to open its own window;
                    // the page asked for a new one, so it gets a new tab
                    // even when one (its own, say) is on that URL.
                    ws.open_browser_tab_in(
                        &key,
                        Some(url.clone()),
                        BrowserOpen::AlwaysNew,
                        window,
                        cx,
                    );
                }
            }
        })
        .detach();
        page
    }

    /// Save the tabs [`BROWSER_SAVE_DELAY`] after the last browser URL
    /// change. A navigation brings several (redirects, a single-page app's
    /// `pushState`), and each full save rewrites and syncs three files on
    /// the UI thread, which WebKit's input shares. Title changes don't
    /// schedule one (an animated title would never stop), so a title is
    /// saved with the next save of any kind. Replacing
    /// the task cancels the previous one, so a burst ends in one save; any
    /// other save (open, close, move, quit, an eviction) clears it, having
    /// written the same state.
    fn schedule_browser_save(&mut self, cx: &mut Context<Self>) {
        self.browser_save = Some(cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(BROWSER_SAVE_DELAY).await;
            let _ = ws.update(cx, |ws, cx| ws.save_panes(cx));
        }));
    }

    /// The project a browser tab in pane `key` belongs to, for its history:
    /// the repository the sidebar groups the pane's worktree under, keyed
    /// by that repository's main checkout. Every pane of a task (each
    /// member, the coordinator) belongs to the task's home repository.
    /// `None` while the pane's repository isn't known (not loaded yet, or
    /// removed).
    pub(crate) fn browser_project(&self, key: &str) -> Option<crate::browser_pane::BrowserProject> {
        let by_name = |name: &str| {
            self.repo_root_for_name(name).map(|root| (root, name.to_string()))
        };
        let (root, name) = match pane_owner(key) {
            PaneOwner::Main(name) => by_name(name)?,
            PaneOwner::Task(task_id) => {
                let task = self.task_store.get(task_id)?;
                // The home member's own registry entry names its main
                // checkout exactly; the repo name is the fallback.
                task.home_member()
                    .and_then(|m| self.manager.registry.get(&m.worktree_id))
                    .map(|e| (e.repo_root.clone(), e.repo.clone()))
                    .or_else(|| by_name(&task.home_repo))?
            }
            PaneOwner::Worktree(id) => {
                let entry = self.manager.registry.get(id)?;
                (entry.repo_root.clone(), entry.repo.clone())
            }
        };
        Some(crate::browser_pane::BrowserProject {
            key: root.to_string_lossy().into_owned(),
            name,
        })
    }

    /// The browser pane whose page should be on screen: the selected
    /// worktree's active tab, when it is a browser tab, the center is drawn
    /// (not covered by the maximized tools panel) and the window isn't
    /// minimized or hidden.
    fn shown_browser(&self) -> Option<EntityId> {
        if self.browser_window_hidden
            || (self.prefs.diff_open && self.tools_maximized)
            || self.center_covered()
        {
            return None;
        }
        let r = self.resolve()?;
        match &self.panes.get(&r.key)?.active_tab()?.content {
            TabContent::Browser(page) => Some(page.entity_id()),
            _ => None,
        }
    }

    /// Something gpui draws over the window is open: a menu, popover,
    /// dialog or screen. The native page sits above everything gpui draws,
    /// so while this is true it hides (see `BrowserPane::set_overlay_open`).
    /// Mirrors what `render` draws as an overlay; a new overlay belongs here.
    ///
    /// A failure toast counts while it shows (ruling R11): the user has to
    /// see it. Not counted, by design: info toasts, the conductor, tooltips
    /// and drag previews. They float over the window without taking it
    /// over, and hiding the page for each would blank it constantly. The
    /// conductor (his figure and his bubble or badge) is cut out of the page
    /// instead, so he shows through it and can be clicked and dragged there
    /// (`browser_pane::set_punch_through`); the rest, where they overlap the
    /// page, are under it. Native `window.prompt`
    /// sheets (NSAlert) are their own window, above the page, and need
    /// nothing.
    ///
    /// A browser tab's own address-bar suggestion list isn't listed here:
    /// the pane hides its page for it itself, in the same frame
    /// (`BrowserPane::page_visible`).
    pub(crate) fn overlay_open(&self, cx: &App) -> bool {
        self.stats_popover || self.failure_toast_showing() || self.modal_open(cx)
    }

    /// The overlays of [`Self::overlay_open`] that take the window over: a
    /// menu, dialog or screen, not the stats popover or a failure toast.
    /// The stats popover closes when one opens (at the top of `render`), so
    /// it never paints over Settings or the like.
    pub(crate) fn modal_open(&self, cx: &App) -> bool {
        self.tab_menu.is_some()
            || self.tab_context_menu.is_some()
            || self.folded_tabs_menu.is_some()
            || self.factory_row_menu.is_some()
            || self.comment_draft.is_some()
            || self.settings_open
            || self.preflight_open
            || self.menu.is_some()
            || self.project_menu.is_some()
            || self.reorder_panel.is_some()
            || self.diff_base_menu.is_some()
            || self.ports_sort_menu.is_some()
            || self.edit_prompt.is_some()
            || self.new_task.is_some()
            || self.start_specialists.is_some()
            || self.close_prompt.is_some()
            || self.confirm_removal.is_some()
            // Drawn only in the scripts editor's bar.
            || (self.ready_menu && self.hooks_edit.is_some())
            || self.ready_confirm.is_some()
            || self.confirm_script_pair.is_some()
            || self.merge_dialog.is_some()
            || self.agent_activity.is_some()
            || self.factory_reader.is_some()
            || self.archived_tasks.is_some()
            || self.archived_projects.is_some()
            // Drawn once its loss check is in (`render_end_confirm`).
            || self.end_confirm.as_ref().is_some_and(|c| c.losses.is_some())
            || self.hook_trust.is_some()
            || self.env_consent.is_some()
            || self.hooks_move.is_some()
            || self.device_shutdown_confirm.is_some()
            || self.zed_modal_open(cx)
            || super::super::ui::app_menu_open()
    }

    /// The one place that decides which browser tab has a native view: the
    /// one [`Self::shown_browser`] names, and no other, in any pane. Every
    /// other browser tab drops its view (it reloads when shown again). The
    /// shown one also hides while [`Self::overlay_open`].
    /// Idempotent; called on tab and worktree switches, on close, and at the
    /// top of every render as the catch-all.
    pub(crate) fn sync_browser_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_browser();
        let overlay = self.overlay_open(cx);
        // The shown tab's project, in case its repository wasn't known when
        // the tab was made (restored before the data loaded).
        let shown_project = shown.and_then(|id| {
            self.panes
                .iter()
                .find(|(_, p)| {
                    p.tabs.iter().any(
                        |t| matches!(&t.content, TabContent::Browser(b) if b.entity_id() == id),
                    )
                })
                .and_then(|(key, _)| self.browser_project(key))
        });
        let pages: Vec<Entity<crate::browser_pane::BrowserPane>> = self
            .panes
            .values()
            .flat_map(|p| p.tabs.iter())
            .filter_map(|t| match &t.content {
                TabContent::Browser(page) => Some(page.clone()),
                _ => None,
            })
            .collect();
        // Hide before show, so two pages are never up at once.
        let (show, hide): (Vec<_>, Vec<_>) = pages
            .into_iter()
            .partition(|page| Some(page.entity_id()) == shown);
        // A blank tab lists the task's servers: Ports' task rows, from its
        // sample, which is taken meanwhile (`ports_needed`), starting now.
        let blank = show.iter().any(|page| page.read(cx).is_blank());
        if blank && !self.blank_browser_shown {
            self.blank_browser_shown = true;
            self.refresh_ports(cx);
        }
        self.blank_browser_shown = blank;
        let running: Vec<crate::browser_pane::RunningServer> = if blank && self.ports_current() {
            self.ports_view()
                .map(|view| {
                    view.task
                        .iter()
                        .map(|row| crate::browser_pane::RunningServer {
                            port: row.port,
                            detail: crate::workspace::ui::ports_panel::port_row_detail(row),
                            url: crate::ports::url_for(row),
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for page in hide {
            page.update(cx, |page, cx| page.set_shown(false, window, cx));
        }
        for page in show {
            // Overlay first, so a view created under an open menu starts
            // hidden rather than flashing up for a frame.
            page.update(cx, |page, cx| {
                page.set_overlay_open(overlay);
                if let Some(project) = shown_project.clone() {
                    page.set_project(Some(project), cx);
                }
                page.set_running(running.clone());
                page.set_shown(true, window, cx);
            });
        }
    }

    /// gpui reports a covered window, another Space, a minimized window and
    /// a hidden app all as `Hidden`. Only the last two drop the page; AppKit
    /// settles those states around the occlusion change, so look again a
    /// moment later. Back to visible, the next render brings the page back.
    pub(crate) fn window_visibility_changed(
        &mut self,
        visibility: gpui::WindowVisibility,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if visibility.is_visible() {
            if self.browser_window_hidden {
                self.browser_window_hidden = false;
                cx.notify();
            }
            self.sync_device_visibility(window, cx);
            return;
        }
        cx.spawn_in(window, async move |ws, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = ws.update_in(cx, |ws, window, cx| {
                if !window.is_visible() && crate::browser_pane::window_is_minimized_or_hidden(window)
                {
                    ws.browser_window_hidden = true;
                    ws.sync_browser_views(window, cx);
                }
                // The Device tab stops streaming while minimised, hidden or
                // covered.
                ws.sync_device_visibility(window, cx);
            });
        })
        .detach();
    }

    /// Drop the least-recently-used pane sets beyond [`MAX_LIVE_PANES`],
    /// keeping the active pane and any panes still starting agents.
    ///
    /// `save_panes` records only live panes, so a browser change still
    /// waiting for its debounced save ([`Self::schedule_browser_save`]) is
    /// saved first: otherwise the evicted pane's new URL would be lost (its
    /// title rides along with that save), and reselecting the worktree
    /// would restore the old page.
    pub(crate) fn evict_stale_panes(&mut self, keep: &str, cx: &App) {
        while self.panes.len() > MAX_LIVE_PANES {
            let Some(victim) = pane_to_evict(&self.panes, keep, &self.pending_agent_launches)
            else {
                break;
            };
            let victim = victim.to_owned();
            if self.browser_save.is_some() {
                self.save_panes(cx);
            }
            log::info!("evicting pane {victim} (over the {MAX_LIVE_PANES}-pane cap)");
            // Dropping the terminal closes its pty and detaches the tmux client.
            self.panes.remove(&victim);
        }
    }

    pub(crate) fn focus_active_pane(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            // "Add a device" sits over Settings, outside its card: while it
            // is open the keyboard belongs to it.
            if self.remote.ui.setup_open
                && self.remote.serve == crate::workspace::remote::RemoteServe::Serving
            {
                self.remote_setup_focus.restore(window, cx);
            } else {
                self.settings_focus.restore(window, cx);
            }
            return;
        }
        // The CPU/memory popover keeps the keyboard while it is open, so its
        // Escape still closes it when something else (a review launch
        // finding its CLI missing, say) asks for the pane's focus. Closing it
        // clears the flag first, so the pane gets its focus back then.
        if self.stats_popover {
            window.focus(&self.stats_focus, cx);
            return;
        }
        // The Factory reader covers the window, and the Factory view or the
        // Workflows page the panes: the keyboard stays in it.
        if self.focus_factory_reader(window, cx)
            || self.focus_hooks_move(window, cx)
            || self.focus_factory_view(window, cx) || self.focus_workflows_view(window, cx)
            || self.focus_schedules_view(window, cx) {
            return;
        }
        let Some(r) = self.resolve() else {
            window.focus(&self.focus_handle, cx);
            return;
        };
        if let Some(p) = self.panes.get(&r.key) {
            let Some(tab) = p.active_tab() else {
                window.focus(&self.focus_handle, cx);
                return;
            };
            let handle = match &tab.content {
                TabContent::Terminal(t) => t.read(cx).focus_handle(cx),
                TabContent::File { item_id, .. } => {
                    if let Some(hosted) = self.service_workspaces.get(&r.key) {
                        let item_id = *item_id;
                        let item = hosted.read(cx).panes().iter().find_map(|pane| {
                            pane.read(cx)
                                .items()
                                .find(|i| i.item_id() == item_id)
                                .cloned()
                        });
                        if let Some(item) = item {
                            hosted.update(cx, |ws, cx| {
                                ws.activate_item(item.as_ref(), true, true, window, cx);
                            });
                            item.item_focus_handle(cx)
                        } else if hosted.read(cx).active_item(cx).is_some() {
                            hosted.read(cx).focus_handle(cx)
                        } else {
                            self.editor_host_focus.clone()
                        }
                    } else {
                        self.editor_host_focus.clone()
                    }
                }
                TabContent::Chat(c) => c.read(cx).focus_handle(cx),
                TabContent::Browser(page) => page.read(cx).activate_focus(cx),
                TabContent::Diff => self.diff_surface_focus.clone(),
                TabContent::ReviewOverview(_) => self.focus_handle.clone(),
                // The tab's own focus once made (with its boxes): the
                // keyboard stays where it is inside the tab.
                TabContent::Factory => {
                    let focus = r
                        .task_id
                        .as_deref()
                        .and_then(|t| self.task_run_panes.get(t))
                        .and_then(|p| p.focus.clone());
                    match focus {
                        Some(focus) => {
                            if !focus.contains_focused(window, cx) {
                                window.focus(&focus, cx);
                            }
                            return;
                        }
                        None => self.focus_handle.clone(),
                    }
                }
                TabContent::Editor(ws) => {
                    if ws.read(cx).active_item(cx).is_some() {
                        ws.read(cx).focus_handle(cx)
                    } else {
                        self.editor_host_focus.clone()
                    }
                }
            };
            window.focus(&handle, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Kill every tmux session backing a worktree's tabs and drop its persisted
    /// record. Used when a worktree is deleted or archived, so agents don't leak
    /// as detached sessions and a later same-named worktree can't reattach to
    /// the old one. Reads the PERSISTED records (not just live panes) so evicted
    /// tabs' sessions are torn down too.
    pub(crate) fn teardown_sessions(&mut self, id: &str) {
        if self.has_tmux {
            let names: Vec<String> = self
                .panes_state
                .worktrees
                .get(id)
                .map(|wp| {
                    wp.tabs
                        .iter()
                        .map(|t| crate::tmux::session_name(id, t.id))
                        .collect()
                })
                .unwrap_or_default();
            for name in names {
                crate::tmux::kill_session(&name);
            }
        }
        self.panes_state.remove(id);
        crate::panes_state::save(&self.panes_path, &mut self.panes_state);
        // The worktree's tabs are gone: so are their remote marks.
        self.remote_unmark(id, None);
    }

    /// Draw the next globally-unique, persisted tab id.
    pub(crate) fn next_tab_id(&mut self) -> u64 {
        // next_tab_id starts at 0 on a fresh install; first id handed out is 1.
        // Catch up with any other instance sharing the file first, so the id
        // (and the tmux session name built from it) is never handed out twice.
        let on_disk = crate::panes_state::load(&self.panes_path).next_tab_id;
        self.panes_state.next_tab_id = self.panes_state.next_tab_id.max(on_disk) + 1;
        let id = self.panes_state.next_tab_id;
        crate::panes_state::save(&self.panes_path, &mut self.panes_state);
        id
    }

    /// Rebuild the persisted tab records for the CURRENTLY-LIVE pane sets and
    /// write them. Worktrees not in `self.panes` right now (evicted, or not yet
    /// restored this session) keep their existing records, so lazy
    /// restore-on-reselect still finds them — eviction stays non-destructive.
    pub(crate) fn save_panes(&mut self, cx: &App) {
        use crate::panes_state::{TabRecord, WorktreePanes};
        // This save covers any browser change still waiting to be saved.
        self.browser_save = None;
        // Collect first to avoid borrowing self.panes and self.panes_state at once.
        let updates: Vec<(String, WorktreePanes)> = self
            .panes
            .iter()
            .map(|(key, pane)| {
                let tabs: Vec<TabRecord> = pane.tabs.iter().filter_map(|t| t.record(cx)).collect();
                let active = saved_active(pane, &tabs);
                // A live agent tab names the pane's agent; with none (it came
                // back as a shell after a restart) keep the kind on record so
                // the pane can still show STOPPED and be restarted.
                // Never a helper's: it is not the pane's own agent.
                let agent = crate::workspace::oo_hub::agent_of_record(
                    &pane
                        .tabs
                        .iter()
                        .map(|t| (t.id, t.agent.clone()))
                        .collect::<Vec<_>>(),
                    &self.oo_helpers,
                    self.panes_state
                        .worktrees
                        .get(key)
                        .and_then(|w| w.agent.clone()),
                );
                // Helpers among this pane's agent tabs: the ones marked now,
                // and any the record had that are still here (a helper that
                // came back as a shell is one no longer).
                let helpers = crate::workspace::oo_hub::pane_helpers(
                    &pane
                        .tabs
                        .iter()
                        .filter(|t| t.agent.is_some())
                        .map(|t| t.id)
                        .collect::<Vec<_>>(),
                    &self.oo_helpers,
                    self.panes_state.worktrees.get(key).map(|w| &w.helpers),
                );
                (
                    key.clone(),
                    WorktreePanes {
                        active,
                        tabs,
                        agent,
                        helpers,
                    },
                )
            })
            .collect();
        for (key, wp) in updates {
            self.panes_state.worktrees.insert(key, wp);
        }
        crate::panes_state::save(&self.panes_path, &mut self.panes_state);
    }

    /// Recreate a worktree's persisted tabs on first build. Live tmux sessions
    /// reattach; dead ones (reboot / killed) come back as a plain shell — never
    /// an unattended agent relaunch. Returns false if there was nothing to
    /// restore.
    pub(crate) fn restore_tabs(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::panes_state::TabRecordKind as K;
        let saved = self.panes_state.worktrees.get(key);
        // Clone out before mutating self.
        let mut records: Vec<(u64, K, String)> = saved
            .map(|s| {
                s.tabs
                    .iter()
                    .map(|t| (t.id, t.kind.clone(), t.title.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let saved_active = saved.and_then(|s| s.active);
        let live = if self.has_tmux {
            crate::tmux::live_sessions()
        } else {
            Vec::new()
        };

        // Adopt this worktree's live tmux sessions the saved list lost track
        // of (another app instance overwrote panes.json, or we died before
        // saving). Their agents are still running with their context; without
        // this they sit detached and invisible while a fresh agent replaces
        // them.
        let known: Vec<u64> = records.iter().map(|r| r.0).collect();
        let orphans = crate::tmux::orphan_tab_ids(key, &live, &known);
        // Status written before this tab existed was dropped. Replay it once
        // the tab is attached, and only for these adopted sessions.
        let mut adopted_agents: Vec<(u64, AgentKind)> = Vec::new();
        if !orphans.is_empty() {
            let starts = crate::tmux::session_start_commands();
            for id in orphans {
                let name = crate::tmux::session_name(key, id);
                let agent = starts
                    .iter()
                    .find(|(n, _)| *n == name)
                    .and_then(|(_, cmd)| crate::tmux::agent_from_start_command(cmd));
                log::info!(
                    "adopting orphaned tmux session {name} ({:?})",
                    agent.as_ref().map(|a| a.1)
                );
                records.push(match agent {
                    Some((kind, prog)) => {
                        adopted_agents.push((id, kind.clone()));
                        (id, K::Agent(kind), prog.to_string())
                    }
                    None => (id, K::Shell, "❯_ shell".to_string()),
                });
                // Never hand this id out again.
                self.panes_state.next_tab_id = self.panes_state.next_tab_id.max(id);
            }
        }
        if records.is_empty() {
            return false;
        }

        // Editor, chat and diff tabs are rebuilt with fresh ids: saved id →
        // new id, so a saved active tab among them is still the one shown.
        let mut renumbered: Vec<(u64, u64)> = Vec::new();
        for (id, kind, title) in records {
            match kind {
                K::Editor => {
                    renumbered.extend(self.reopen_tab(key, id, TabKind::Editor, window, cx))
                }
                K::Chat => renumbered.extend(self.reopen_tab(key, id, TabKind::Chat, window, cx)),
                K::Diff => renumbered.extend(self.reopen_tab(key, id, TabKind::Diff, window, cx)),
                K::ReviewOverview(saved) => {
                    let mut overview = OverviewTab {
                        preferences: self.prefs.review_overview.clone(),
                        ..Default::default()
                    };
                    if let Some(saved) = saved {
                        overview.set_report(saved, cx);
                    }
                    self.attach_tab(
                        key,
                        Tab {
                            id,
                            title,
                            content: TabContent::ReviewOverview(overview),
                            agent: None,
                        },
                    );
                }
                // In place, with its saved id, like Review Overview. No
                // native view yet: `sync_browser_views` makes one if this
                // ends up the visible tab.
                K::Browser { url, title } => {
                    // Saved before `0.0.0.0`/`[::]` loaded through loopback.
                    let url = (!url.is_empty())
                        .then(|| crate::link_routing::loopback_for_unspecified(&url));
                    // Last session recorded its visit.
                    let page = self.new_browser_pane(
                        key,
                        url,
                        title,
                        crate::browser_pane::PageLoad::Restored,
                        window,
                        cx,
                    );
                    let title = page.read(cx).label();
                    self.attach_tab(
                        key,
                        Tab {
                            id,
                            title,
                            content: TabContent::Browser(page),
                            agent: None,
                        },
                    );
                }
                K::Shell => self.restore_terminal_tab(key, id, None, &title, &live, window, cx),
                K::Agent(a) => {
                    self.restore_terminal_tab(key, id, Some(a), &title, &live, window, cx)
                }
            }
        }

        // Restore the active tab: the saved one, under its new id when it
        // was rebuilt with one.
        if let Some(pane) = self.panes.get_mut(key) {
            let tabs: Vec<u64> = pane.tabs.iter().map(|t| t.id).collect();
            let agents: Vec<u64> = pane
                .tabs
                .iter()
                .filter(|t| t.agent.is_some())
                .map(|t| t.id)
                .collect();
            if let Some(active) = restored_active(saved_active, &renumbered, &tabs, &agents) {
                pane.active = active;
                self.focus_active_pane(window, cx);
            }
        }
        let restored = self.panes.contains_key(key);
        if restored {
            self.replay_adopted_status(key, &adopted_agents, window, cx);
            self.save_panes(cx);
        }
        restored
    }

    /// Re-read status for sessions adopted after their first signal was dropped.
    /// A tab that is still closed stays rejected: nothing here invents one.
    fn replay_adopted_status(
        &mut self,
        key: &str,
        adopted: &[(u64, AgentKind)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .resolve()
            .filter(|r| r.key == key)
            .map(|r| r.path.clone())
        else {
            return;
        };
        for (id, kind) in adopted {
            let Some(signal) = saved_tab_signal(&root, *id, kind.clone()) else {
                continue;
            };
            self.apply_agent(signal, window.is_window_active(), cx);
        }
    }

    /// The review CLI is not installed. Drop the pending tab instead of
    /// opening a shell the report would never reach. The overview tab still
    /// holds the report.
    fn abandon_missing_review_cli(
        &mut self,
        key: &str,
        tab_id: u64,
        kind_label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.panes.get_mut(key)
            && let Some(ix) = pane.tabs.iter().position(|t| t.id == tab_id)
        {
            pane.remove_tab_at(ix);
        }
        self.oo_tab_closed(tab_id);
        self.pending_agent_launches.remove(&tab_id);
        self.set_note(format!(
            "{kind_label} is not on PATH. The review was not opened in a terminal. The report is still in Review Overview."
        ));
        self.focus_active_pane(window, cx);
        self.save_panes(cx);
        cx.notify();
    }

    /// Rebuild one terminal/agent tab, preserving its persisted id. Live session
    /// → reattach (`attach_only`); dead → plain shell in the worktree.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_terminal_tab(
        &mut self,
        key: &str,
        id: u64,
        agent: Option<AgentKind>,
        title: &str,
        live: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.resolve() else { return };
        let name = crate::tmux::session_name(key, id);
        let alive = self.has_tmux && crate::tmux::is_live(&name, live);
        // An environment's Start tab is only ever attached: made again as a
        // plain shell under its session name, it would pass for the
        // environment. `live` may be empty because tmux could not be asked.
        let start_tab = self.envs.is_start_session(&name);
        // Keep the agent mark only when we actually reattached a live agent
        // session; a dead agent comes back as a plain shell.
        let mark = if alive { agent } else { None };
        let session = self
            .has_tmux
            .then(|| crate::terminal_pane::TerminalSession {
                name,
                attach_only: alive || start_tab,
                // Ignored when reattaching; a dead session is recreated here and
                // should come back with the same environment a fresh tab gets.
                env: self.pane_env(&r),
            });
        // Restore never passes a command: a live session is reattached
        // (attach_only ignores it), a dead one is a plain shell.
        let content = TabContent::Terminal(cx.new(|cx| {
            crate::terminal_pane::TerminalPane::new(r.path.clone(), None, session, window, cx)
        }));

        self.attach_tab(
            key,
            Tab {
                id,
                title: title.to_string(),
                content,
                agent: mark,
            },
        );
    }

    /// Rebuild saved tab `saved_id` of pane `key` as a new `kind` tab, which
    /// draws a fresh id. Returns `(saved_id, new id)` when one tab was added.
    fn reopen_tab(
        &mut self,
        key: &str,
        saved_id: u64,
        kind: TabKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(u64, u64)> {
        let ids = |ws: &Self| -> Vec<u64> {
            ws.panes
                .get(key)
                .map(|p| p.tabs.iter().map(|t| t.id).collect())
                .unwrap_or_default()
        };
        let before = ids(self);
        self.open_tab(kind, window, cx);
        match ids(self).into_iter().filter(|t| !before.contains(t)).collect::<Vec<_>>()[..] {
            [new_id] => Some((saved_id, new_id)),
            _ => None,
        }
    }

    /// Give every live pane set of `task_id` its pinned Factory tab, first,
    /// when the task has a factory run ([`Self::task_has_factory_run`]),
    /// and the task its run pane (`task_run_panes`). A set that already has
    /// the tab keeps it; the active tab stays (a set showing none shows the
    /// new tab). Sets that are not live are left alone: a bare set would stop
    /// `make_pane_live` restoring the saved tabs, so the tab comes when the
    /// set is built. The tab is never saved, so this is how it comes back.
    pub(crate) fn ensure_factory_tab(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let owned = |key: &str| pane_owner(key) == PaneOwner::Task(task_id);
        let missing: Vec<String> = self
            .panes
            .iter()
            .filter(|(key, pane)| owned(key) && !pane.has_factory_tab())
            .map(|(key, _)| key.clone())
            .collect();
        // Nothing to add (asked on every select): skip the run lookup, which
        // may read the task's run files.
        let has_tab = self
            .panes
            .iter()
            .any(|(key, pane)| owned(key) && pane.has_factory_tab());
        if missing.is_empty() && (!has_tab || self.task_run_panes.contains_key(task_id)) {
            return;
        }
        if !self.task_has_factory_run(task_id) {
            return;
        }
        for key in &missing {
            let id = self.next_tab_id();
            if let Some(pane) = self.panes.get_mut(key) {
                pane.add_factory_tab(id, false);
            }
        }
        if self
            .panes
            .iter()
            .any(|(key, pane)| owned(key) && pane.has_factory_tab())
        {
            self.task_run_panes
                .entry(task_id.to_string())
                .or_insert_with(ui::factory_view::RunPane::new);
        }
        if !missing.is_empty() {
            cx.notify();
        }
    }

    /// Whether task `task_id` has a factory run to show in a Factory tab:
    /// one on the board, or one this session has loaded (a run just
    /// started is loaded before the board lists it), else one in the task's
    /// run files. The last answers before the first board load lands: at
    /// startup panes are restored before it, and only resumable runs are
    /// loaded, so a task whose run is Completed would get its tab late,
    /// after the restore chose another tab. See [`has_factory_run`].
    pub(crate) fn task_has_factory_run(&self, task_id: &str) -> bool {
        let task = self.task_store.get(task_id);
        has_factory_run(
            task,
            &self.factory_board,
            self.factory_newest_run_id(task_id).is_some(),
            || task.is_some_and(|t| factory_runs_on_disk(&self.data_dir.join("tasks"), t)),
        )
    }

    /// Ensure the Factory tab ([`Self::ensure_factory_tab`]) for each task
    /// with a live pane set that lacks one while the task has a run: after
    /// a board load, which may list a run another instance started. First
    /// drops the run panes of tasks gone or archived (the other build may
    /// have ended them).
    pub(crate) fn ensure_factory_tabs(&mut self, cx: &mut Context<Self>) {
        retain_task_run_panes(&mut self.task_run_panes, self.task_store.tasks());
        let wanted = factory_tab_wanted(&self.panes, |task_id| self.task_has_factory_run(task_id));
        for task_id in wanted {
            self.ensure_factory_tab(&task_id, cx);
        }
    }

    /// Make pane set `key`'s Factory tab its active tab, focused when the
    /// set is the one on screen. Nothing happens for a set without one. See
    /// [`Self::activate_factory_tab`] for the run bar's, by task.
    pub(crate) fn show_factory_tab(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.panes.get_mut(key) else {
            return;
        };
        let Some(id) = pane.tabs.iter().find(|t| t.pinned()).map(|t| t.id) else {
            return;
        };
        pane.active = id;
        if self.resolve().is_some_and(|r| r.key == key) {
            // Off a tab that may be a browser page, onto the run.
            self.sync_browser_views(window, cx);
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    fn attach_tab(&mut self, key: &str, tab: Tab) {
        self.attach_tab_with(key, tab, true);
    }

    /// Add `tab` to pane `key` without bringing it to the front (an
    /// environment's Start tab).
    pub(crate) fn attach_tab_inactive(&mut self, key: &str, tab: Tab) {
        let had = self.panes.get(key).is_some_and(|p| !p.tabs.is_empty());
        self.attach_tab_with(key, tab, !had);
    }

    /// [`Self::attach_tab`], making `tab` the pane's active tab only when
    /// `activate` says so.
    fn attach_tab_with(&mut self, key: &str, tab: Tab, activate: bool) {
        self.pane_clock = self.pane_clock.wrapping_add(1);
        let pane = self
            .panes
            .entry(key.to_string())
            .or_insert_with(|| PaneSet {
                tabs: Vec::new(),
                active: 0,
                last_used: 0,
            });
        pane.last_used = self.pane_clock;
        if activate {
            pane.active = tab.id;
        }
        pane.tabs.push(tab);
    }
}

/// The active tab of a pane just restored from its saved tabs: the saved
/// active tab, by its new id when it was rebuilt with one (`renumbered`,
/// saved id → new id), if it is among `tabs`. With no usable saved choice
/// (tabs recovered from orphaned tmux sessions, say), the oldest of
/// `agents`: the one holding the longest conversation and the one A2A
/// delivers to, not whichever tab happened to be rebuilt last. `None`
/// leaves the pane on the last tab rebuilt.
/// A closed tab's tmux session, left for a background thread to end
/// ([`HarnessWorkspace::close_tab_with`]).
struct EndSession {
    session: String,
    /// The worktree root and tab id of an agent tab, whose status file goes
    /// again once its session has ended.
    status: Option<(PathBuf, u64)>,
}

impl EndSession {
    /// End the session, then drop the agent's status file. Blocks on tmux.
    fn finish(self) {
        crate::tmux::kill_session(&self.session);
        if let Some((root, id)) = self.status {
            agent_runtime::remove_status_file(&root, Some(id));
        }
    }
}

fn restored_active(
    saved: Option<u64>,
    renumbered: &[(u64, u64)],
    tabs: &[u64],
    agents: &[u64],
) -> Option<u64> {
    saved
        .map(|a| {
            renumbered
                .iter()
                .find(|(old, _)| *old == a)
                .map_or(a, |(_, new)| *new)
        })
        .filter(|a| tabs.contains(a))
        .or_else(|| agents.iter().copied().min())
}

/// Whether `task` has a factory run for its Factory tab: one listed on
/// `board`, or one this session has `loaded`, else one `on_disk` finds
/// (asked last: it reads files). A task that is gone or archived has none:
/// its run pane is dropped ([`retain_task_run_panes`]).
fn has_factory_run(
    task: Option<&worktrees::Task>,
    board: &[super::factory_board::BoardEntry],
    loaded: bool,
    on_disk: impl FnOnce() -> bool,
) -> bool {
    let Some(task) = task.filter(|t| !t.archived) else {
        return false;
    };
    loaded || board.iter().any(|e| e.task_id == task.id) || on_disk()
}

/// Whether `task`'s run folder under `tasks_root` holds a run the board
/// would list: the board's own per-task read ([`::factory::load_runs`]),
/// for this one task's runs only. A task the board doesn't list (more than
/// one project) has none.
fn factory_runs_on_disk(tasks_root: &Path, task: &worktrees::Task) -> bool {
    super::factory_board::on_board(task)
        && !::factory::load_runs(&::factory::runs_dir(tasks_root, &task.slug)).is_empty()
}

/// Whether a pane set just built shows its Factory tab rather than the tab
/// the build chose: when nothing was restored (it opened afresh on a
/// Shell), or the set was saved with no active tab, as it is while on its
/// Factory tab ([`saved_active`]).
pub(super) fn factory_tab_first_shown(restored: bool, saved_active: Option<u64>) -> bool {
    !restored || saved_active.is_none()
}

/// The tasks, each once and in key order, with a live pane set in `panes`
/// that lacks its Factory tab while `has_run` says the task has a run.
fn factory_tab_wanted(
    panes: &HashMap<String, PaneSet>,
    has_run: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut wanted: Vec<String> = panes
        .iter()
        .filter(|(_, pane)| !pane.has_factory_tab())
        .filter_map(|(key, _)| match pane_owner(key) {
            PaneOwner::Task(task_id) if has_run(task_id) => Some(task_id.to_string()),
            _ => None,
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    wanted
}

/// Drop the run panes of task Factory tabs whose task is gone from `tasks`
/// or archived.
fn retain_task_run_panes(
    run_panes: &mut HashMap<String, ui::factory_view::RunPane>,
    tasks: &[worktrees::Task],
) {
    run_panes.retain(|task_id, _| tasks.iter().any(|t| &t.id == task_id && !t.archived));
}

/// The active tab `save_panes` records for `pane`, whose saved tabs are
/// `saved`: its active tab, else the first saved. `None` while the pinned
/// Factory tab is active: it is never saved, and a pane restored with no
/// active tab shows it again (`make_pane_live`).
fn saved_active(pane: &PaneSet, saved: &[crate::panes_state::TabRecord]) -> Option<u64> {
    if pane.active_tab().is_some_and(Tab::pinned) {
        return None;
    }
    saved
        .iter()
        .find(|t| t.id == pane.active)
        .map(|t| t.id)
        .or_else(|| saved.first().map(|t| t.id))
}

/// Whether closing tab `id` of `pane` would close a pinned tab, which never
/// closes.
fn closes_pinned(pane: &PaneSet, id: u64) -> bool {
    pane.tabs.iter().any(|t| t.id == id && t.pinned())
}

/// Whether a tab opened into `pane` becomes its active tab: when the opener
/// asked for that, or when the pane has no tab to show (none yet, or a set
/// made only for file tabs). Otherwise the pane keeps showing what it showed.
fn shows_new_tab(asked: bool, pane: Option<&PaneSet>) -> bool {
    asked || pane.is_none_or(|p| p.active_tab().is_none())
}

/// The selection whose pane key is `key`: the inverse of `resolve`'s keys,
/// for building a pane that is not selected. A caller checks the round trip
/// (a legacy `task:<id>` key, say, has no selection).
fn selection_for_pane_key(key: &str) -> Selection {
    if let Some(repo) = key.strip_prefix("main:") {
        Selection::Main(repo.to_string())
    } else if let Some((task_id, member)) = a2a_broker::parse_task_member_pane_key(key) {
        Selection::Task {
            task_id: task_id.to_string(),
            // The coordinator is what a task selection with no member shows.
            member_id: (member != a2a_broker::COORDINATOR_TENANT).then(|| member.to_string()),
        }
    } else {
        Selection::Worktree(key.to_string())
    }
}

/// How long after a browser tab's last URL change its save runs.
const BROWSER_SAVE_DELAY: Duration = Duration::from_secs(1);

/// Whether opening a URL in a browser tab may land on a tab already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrowserOpen {
    /// An open from the app (a routed link, Ports' Open): focus the tab
    /// already on that URL, if any.
    ReuseSameUrl,
    /// A page's new-window request (`target=_blank`, `window.open`): always
    /// a tab of its own.
    AlwaysNew,
}

/// What a pane key names, for finding the repository it belongs to
/// ([`HarnessWorkspace::browser_project`]): the keys `resolve` gives panes.
#[derive(Debug, PartialEq, Eq)]
enum PaneOwner<'a> {
    /// `main:<repo name>`: a repository's main checkout.
    Main(&'a str),
    /// `task:<id>:member:<worktree>` (the coordinator's included) or the
    /// legacy `task:<id>`: a task.
    Task(&'a str),
    /// Anything else: a lone worktree's id.
    Worktree(&'a str),
}

fn pane_owner(key: &str) -> PaneOwner<'_> {
    if let Some(name) = key.strip_prefix("main:") {
        PaneOwner::Main(name)
    } else if let Some((task_id, _)) = a2a_broker::parse_task_member_pane_key(key) {
        PaneOwner::Task(task_id)
    } else if let Some(task_id) = a2a_broker::parse_legacy_task_pane_key(key) {
        PaneOwner::Task(task_id)
    } else {
        PaneOwner::Worktree(key)
    }
}

/// The tab an open of `url` lands on instead of a new one, if any: never
/// for a blank tab (`None`) or [`BrowserOpen::AlwaysNew`].
pub(crate) fn reusable_browser_tab(
    tabs: &[crate::panes_state::TabRecord],
    url: Option<&str>,
    how: BrowserOpen,
) -> Option<u64> {
    match how {
        BrowserOpen::ReuseSameUrl => find_browser_tab(tabs, url?),
        BrowserOpen::AlwaysNew => None,
    }
}

/// The browser tab among `tabs` showing `url`, compared as parsed URLs (so
/// `http://localhost:3000` matches `http://localhost:3000/`). A blank tab, or
/// an unparsable `url`, never matches.
pub(crate) fn find_browser_tab(tabs: &[crate::panes_state::TabRecord], url: &str) -> Option<u64> {
    use crate::panes_state::TabRecordKind as K;
    let comparable = |u: &str| url::Url::parse(u.trim()).ok().map(String::from);
    let want = comparable(url)?;
    tabs.iter().find_map(|t| match &t.kind {
        K::Browser { url, .. } if comparable(url).as_ref() == Some(&want) => Some(t.id),
        _ => None,
    })
}

/// The status file an adopted tab already wrote. `Unknown`, a missing file
/// and one git tracks stay quiet: there is nothing to replay.
fn saved_tab_signal(root: &Path, tab_id: u64, fallback: AgentKind) -> Option<AgentSignal> {
    let bytes = agent_runtime::read_status_file(root, Some(tab_id))?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SavedTabStatus {
        state: AgentState,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        session_file: Option<String>,
        #[serde(default)]
        tool: Option<agent_runtime::ToolCall>,
    }
    let saved: SavedTabStatus = serde_json::from_slice(&bytes).ok()?;
    if saved.state == AgentState::Unknown {
        return None;
    }
    let reason = match saved.state {
        AgentState::Waiting => agent_runtime::WaitReason::PermissionPrompt,
        AgentState::Idle => agent_runtime::WaitReason::TurnComplete,
        AgentState::Running | AgentState::Unknown => agent_runtime::WaitReason::None,
    };
    Some(AgentSignal {
        worktree_root: root.to_path_buf(),
        tab_id: Some(tab_id),
        kind: saved
            .agent
            .as_deref()
            .map(AgentKind::from)
            .unwrap_or(fallback),
        state: saved.state,
        reason,
        session_file: saved.session_file.map(PathBuf::from),
        tool: saved.tool,
    })
}

fn pane_to_evict<'a>(
    panes: &'a HashMap<String, PaneSet>,
    active: &str,
    pending_launches: &std::collections::HashSet<u64>,
) -> Option<&'a str> {
    panes
        .iter()
        .filter(|(key, pane)| {
            key.as_str() != active
                && !pane
                    .tabs
                    .iter()
                    .any(|tab| pending_launches.contains(&tab.id))
        })
        .min_by_key(|(_, pane)| pane.last_used)
        .map(|(key, _)| key.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn a_pane_key_names_its_checkout_task_or_worktree() {
        assert_eq!(pane_owner("main:omar-harness"), PaneOwner::Main("omar-harness"));
        assert_eq!(
            pane_owner(&a2a_broker::task_member_pane_key("auth", "omar-harness/auth")),
            PaneOwner::Task("auth")
        );
        assert_eq!(
            pane_owner(&a2a_broker::coordinator_pane_key("auth")),
            PaneOwner::Task("auth")
        );
        assert_eq!(pane_owner("task:auth"), PaneOwner::Task("auth"));
        assert_eq!(
            pane_owner("omar-harness/fix-login"),
            PaneOwner::Worktree("omar-harness/fix-login")
        );
    }

    #[test]
    fn a_restored_pane_keeps_an_active_tab_that_came_back_with_a_new_id() {
        // Saved: shell 5 and diff 11, the diff active. A diff, editor or
        // chat tab is rebuilt with a fresh id: here 12.
        assert_eq!(restored_active(Some(11), &[(11, 12)], &[5, 12], &[]), Some(12));
        // An agent tab keeps its id.
        assert_eq!(restored_active(Some(8), &[(11, 12)], &[8, 12], &[8]), Some(8));
        // A saved active that is gone: the oldest agent, else no choice.
        assert_eq!(restored_active(Some(4), &[], &[5, 8, 9], &[9, 8]), Some(8));
        assert_eq!(restored_active(None, &[], &[5], &[]), None);
    }

    #[test]
    fn a_background_tab_leaves_the_active_tab_alone_unless_there_is_none() {
        let pane = |active| PaneSet {
            tabs: vec![Tab {
                id: 1,
                title: String::new(),
                content: TabContent::Diff,
                agent: None,
            }],
            active,
            last_used: 0,
        };
        // A tab the user asked for always shows.
        assert!(shows_new_tab(true, Some(&pane(1))));
        // A background tab does not replace the tab on screen.
        assert!(!shows_new_tab(false, Some(&pane(1))));
        // With nothing to show (no set yet, or no valid active tab), it shows.
        assert!(shows_new_tab(false, None));
        assert!(shows_new_tab(false, Some(&pane(0))));
    }

    #[test]
    fn a_pane_key_maps_back_to_the_selection_that_shows_it() {
        assert_eq!(
            selection_for_pane_key("main:omar-harness"),
            Selection::Main("omar-harness".into())
        );
        assert_eq!(
            selection_for_pane_key(&a2a_broker::task_member_pane_key(
                "auth",
                "omar-harness/auth"
            )),
            Selection::Task {
                task_id: "auth".into(),
                member_id: Some("omar-harness/auth".into()),
            }
        );
        assert_eq!(
            selection_for_pane_key(&a2a_broker::coordinator_pane_key("auth")),
            Selection::Task {
                task_id: "auth".into(),
                member_id: None,
            }
        );
        assert_eq!(
            selection_for_pane_key("omar-harness/fix-login"),
            Selection::Worktree("omar-harness/fix-login".into())
        );
    }

    #[test]
    fn closing_a_tab_selects_the_next_tab_then_the_previous() {
        for (ids, active, closing, expected) in [
            (&[1, 3, 2][..], 1, 0, 3),
            (&[1, 3, 2][..], 3, 1, 2),
            (&[1, 3, 2][..], 2, 2, 3),
            (&[1, 3, 2][..], 1, 1, 1),
            (&[1][..], 1, 0, 0),
        ] {
            let mut pane = PaneSet {
                tabs: ids
                    .iter()
                    .map(|&id| Tab {
                        id,
                        title: String::new(),
                        content: TabContent::Diff,
                        agent: None,
                    })
                    .collect(),
                active,
                last_used: 0,
            };

            pane.remove_tab_at(closing);

            assert_eq!(
                pane.active, expected,
                "closing tab {} in {ids:?}",
                ids[closing]
            );
        }
    }

    #[test]
    fn new_browser_tabs_land_after_the_active_tab() {
        let tab = |id| Tab {
            id,
            title: String::new(),
            content: TabContent::Diff,
            agent: None,
        };
        let mut pane = PaneSet {
            tabs: vec![tab(1), tab(2), tab(3)],
            active: 2,
            last_used: 0,
        };
        pane.insert_after_active(tab(9));
        let ids: Vec<u64> = pane.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, [1, 2, 9, 3]);
        assert_eq!(pane.active, 9);
        // No active tab: at the end.
        pane.active = 0;
        pane.insert_after_active(tab(10));
        let ids: Vec<u64> = pane.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, [1, 2, 9, 3, 10]);
    }

    #[test]
    fn find_browser_tab_matches_the_same_url_only() {
        use crate::panes_state::{TabRecord, TabRecordKind};
        let browser = |id: u64, url: &str| TabRecord {
            id,
            kind: TabRecordKind::Browser {
                url: url.into(),
                title: None,
            },
            title: "Browser".into(),
        };
        let tabs = vec![
            TabRecord {
                id: 1,
                kind: TabRecordKind::Shell,
                title: "Shell".into(),
            },
            browser(2, ""),
            browser(3, "http://localhost:3000/"),
            browser(4, "http://localhost:3000/docs"),
        ];
        // Equal after URL normalization (trailing slash, case of the host).
        assert_eq!(find_browser_tab(&tabs, "http://localhost:3000"), Some(3));
        assert_eq!(find_browser_tab(&tabs, "http://LOCALHOST:3000/"), Some(3));
        assert_eq!(find_browser_tab(&tabs, "http://localhost:3000/docs"), Some(4));
        // A different path, port or scheme is another page.
        assert_eq!(find_browser_tab(&tabs, "http://localhost:3000/other"), None);
        assert_eq!(find_browser_tab(&tabs, "http://localhost:3001/"), None);
        assert_eq!(find_browser_tab(&tabs, "https://localhost:3000/"), None);
        // A blank tab is never "the same page".
        assert_eq!(find_browser_tab(&tabs, ""), None);
        // App opens reuse the tab; a page's new window never does, even on
        // its own URL; a blank tab is always new.
        let url = Some("http://localhost:3000/");
        assert_eq!(reusable_browser_tab(&tabs, url, BrowserOpen::ReuseSameUrl), Some(3));
        assert_eq!(reusable_browser_tab(&tabs, url, BrowserOpen::AlwaysNew), None);
        assert_eq!(reusable_browser_tab(&tabs, None, BrowserOpen::ReuseSameUrl), None);
    }

    #[test]
    fn bulk_agent_launches_can_exceed_the_pane_cap_until_startup_finishes() {
        let mut pending = HashSet::new();
        let mut panes = HashMap::new();
        for id in 0..=MAX_LIVE_PANES as u64 {
            pending.insert(id);
            panes.insert(
                id.to_string(),
                PaneSet {
                    tabs: vec![Tab {
                        id,
                        title: String::new(),
                        content: TabContent::Diff,
                        agent: Some(AgentKind::OpenCode),
                    }],
                    active: id,
                    last_used: id,
                },
            );
        }

        assert!(panes.len() > MAX_LIVE_PANES);
        assert_eq!(pane_to_evict(&panes, "2", &pending), None);
        pending.remove(&2);
        assert_eq!(pane_to_evict(&panes, "2", &pending), None);
        pending.remove(&1);
        assert_eq!(pane_to_evict(&panes, "2", &pending), Some("1"));
        pending.remove(&0);
        assert_eq!(pane_to_evict(&panes, "2", &pending), Some("0"));
    }

    #[test]
    fn a_saved_tab_status_git_tracks_is_not_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let path = agent_runtime::status_path(&root, Some(7));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"state":"waiting","agent":"codex"}"#).unwrap();
        let config = dir.path().join("gitconfig");
        std::fs::write(&config, "").unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(&root)
                .env("GIT_CONFIG_GLOBAL", &config)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", dir.path())
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        assert!(saved_tab_signal(&root, 7, AgentKind::Codex).is_some());
        git(&["init", "-q"]);
        git(&["add", "-f", ".harness/status-tab-7.json"]);
        git(&["commit", "-q", "-m", "init"]);
        assert!(saved_tab_signal(&root, 7, AgentKind::Codex).is_none());
    }

    #[test]
    fn a_saved_tab_status_becomes_a_signal_and_unknown_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = agent_runtime::status_path(root, Some(7));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"state":"waiting","agent":"codex","sessionFile":"/tmp/s.jsonl","tool":{"name":"shell"}}"#,
        )
        .unwrap();
        let signal = saved_tab_signal(root, 7, AgentKind::ClaudeCode).unwrap();
        assert_eq!(signal.tab_id, Some(7));
        assert_eq!(signal.kind, AgentKind::Codex);
        assert_eq!(signal.state, AgentState::Waiting);
        assert_eq!(signal.reason, agent_runtime::WaitReason::PermissionPrompt);
        assert_eq!(
            signal.session_file.as_deref(),
            Some(Path::new("/tmp/s.jsonl"))
        );
        assert_eq!(signal.tool.unwrap().name, "shell");

        std::fs::write(&path, r#"{"state":"unknown"}"#).unwrap();
        assert!(saved_tab_signal(root, 7, AgentKind::Codex).is_none());
        assert!(saved_tab_signal(root, 8, AgentKind::Codex).is_none());

        std::fs::write(&path, r#"{"state":"idle"}"#).unwrap();
        let signal = saved_tab_signal(root, 7, AgentKind::Pi).unwrap();
        assert_eq!(signal.kind, AgentKind::Pi);
        assert_eq!(signal.reason, agent_runtime::WaitReason::TurnComplete);
    }

    fn tab(id: u64, content: TabContent) -> Tab {
        Tab {
            id,
            title: String::new(),
            content,
            agent: None,
        }
    }

    /// A pane set of `ids` (Diff tabs, standing in for any kind) with
    /// `active`.
    fn pane_of(ids: &[u64], active: u64) -> PaneSet {
        PaneSet {
            tabs: ids.iter().map(|&id| tab(id, TabContent::Diff)).collect(),
            active,
            last_used: 0,
        }
    }

    fn ids(pane: &PaneSet) -> Vec<u64> {
        pane.tabs.iter().map(|t| t.id).collect()
    }

    /// A board entry for a run of task `task_id`.
    fn listed(task_id: &str) -> crate::workspace::factory_board::BoardEntry {
        let mut run = crate::workspace::factory_board::tests::run(
            "run-1",
            "1",
            ::factory::RunState::Completed,
        );
        run.task_id = task_id.into();
        crate::workspace::factory_board::BoardEntry {
            run,
            task_id: task_id.into(),
            task_name: "T".into(),
            task_slug: task_id.into(),
            repo: "r".into(),
            newest: true,
            archived: false,
            workflow: crate::workspace::factory_board::EntryWorkflow::Missing,
            kept_prompts: HashSet::new(),
            brief_files: HashMap::new(),
            verify_words: Vec::new(),
        }
    }

    #[test]
    fn ensure_factory_tab_keeps_restored_active() {
        // Restored: shell 5 and agent 8, the agent active.
        let mut pane = pane_of(&[5, 8], 8);
        assert!(pane.add_factory_tab(20, false));
        assert_eq!(ids(&pane), [20, 5, 8], "first in the strip");
        assert!(pane.tabs[0].pinned());
        assert_eq!(pane.active, 8, "the restored active tab stays");
        // Already there: nothing added, nothing moved.
        assert!(!pane.add_factory_tab(21, true));
        assert_eq!((ids(&pane), pane.active), (vec![20, 5, 8], 8));
        // Opened afresh (asked), or a set showing no tab: the Factory tab shows.
        let mut fresh = pane_of(&[5], 5);
        fresh.add_factory_tab(20, true);
        assert_eq!(fresh.active, 20);
        let mut blank = pane_of(&[5], 0);
        blank.add_factory_tab(20, false);
        assert_eq!(blank.active, 20);
    }

    #[test]
    fn move_tab_never_passes_the_factory_tab() {
        let mut pane = pane_of(&[2, 3, 4], 3);
        pane.add_factory_tab(1, false);
        assert_eq!(pinned_count(&pane), 1);
        assert_eq!(pinned_count(&pane_of(&[2, 3], 2)), 0);
        // Dropped on the Factory tab: lands just after it.
        assert_eq!(pane.dropped_order(4, 1), [1, 4, 2, 3]);
        assert_eq!(pane.dropped_order(2, 1), [1, 2, 3, 4]);
        // The Factory tab itself doesn't move.
        assert_eq!(pane.dropped_order(1, 4), [1, 2, 3, 4]);
        // Other moves are as before.
        assert_eq!(pane.dropped_order(4, 2), [1, 4, 2, 3]);
        assert_eq!(pane.dropped_order(2, 4), [1, 3, 4, 2]);
        // An insert (a preview's freed slot) is kept after it too.
        assert_eq!(clamp_drop_index(&pane, 0), 1);
        assert_eq!(clamp_drop_index(&pane, 3), 3);
        assert_eq!(clamp_drop_index(&pane_of(&[2], 2), 0), 0);
    }

    #[test]
    fn closing_the_last_other_tab_leaves_factory() {
        let mut pane = pane_of(&[5], 5);
        pane.add_factory_tab(1, false);
        pane.remove_tab_at(1);
        // `close_tab` gives a shell back only to a set with no tabs: this
        // one shows its Factory tab.
        assert_eq!(ids(&pane), [1]);
        assert!(!pane.tabs.is_empty());
        assert_eq!(pane.active, 1);
    }

    #[test]
    fn factory_tab_not_closable() {
        let mut pane = pane_of(&[5], 5);
        pane.add_factory_tab(1, false);
        // The × and ⌘W (`request_close_tab`) and `close_tab` all refuse it.
        assert!(closes_pinned(&pane, 1));
        assert!(!closes_pinned(&pane, 5));
        assert!(!closes_pinned(&pane, 99));
        assert!(pane.tabs[0].pinned() && !pane.tabs[1].pinned());
    }

    #[test]
    fn factory_tab_not_persisted() {
        // `kind_tag` (and so `record`) gives `None` for an unsaved tab.
        assert!(!tab(1, TabContent::Factory).persisted());
        assert!(!tab(2, TabContent::File { item_id: gpui::EntityId::from(1u64), preview: false }).persisted());
        assert!(tab(3, TabContent::Diff).persisted());
    }

    #[test]
    fn a_pane_on_its_factory_tab_is_saved_with_no_active_tab() {
        let records = |ids: &[u64]| -> Vec<crate::panes_state::TabRecord> {
            ids.iter()
                .map(|&id| crate::panes_state::TabRecord {
                    id,
                    kind: crate::panes_state::TabRecordKind::Shell,
                    title: String::new(),
                })
                .collect()
        };
        let mut pane = pane_of(&[5, 8], 8);
        pane.add_factory_tab(1, false);
        // On a saved tab: that one.
        assert_eq!(saved_active(&pane, &records(&[5, 8])), Some(8));
        // On the Factory tab: none, so the restore shows it again (not the
        // first saved tab).
        pane.active = 1;
        assert_eq!(saved_active(&pane, &records(&[5, 8])), None);
        // A set with no Factory tab and an unsaved active tab: the first, as before.
        assert_eq!(saved_active(&pane_of(&[5, 9], 9), &records(&[5])), Some(5));
    }

    #[test]
    fn restart_on_a_completed_run_restores_onto_the_factory_tab() {
        use crate::workspace::factory_board::tests::{run, task, write_run};
        // Restart: the board hasn't loaded and a Completed run isn't loaded
        // (only resumable ones are), but its run file is there.
        let root = tempfile::tempdir().unwrap();
        let t = task("t", 1, false);
        assert!(!factory_runs_on_disk(root.path(), &t), "no runs yet");
        write_run(root.path(), "t", &run("r1", "1", ::factory::RunState::Completed));
        let on_disk = || factory_runs_on_disk(root.path(), &t);
        assert!(has_factory_run(Some(&t), &[], false, on_disk));
        // A task of two projects is never on the board.
        let two = task("t", 2, false);
        assert!(!factory_runs_on_disk(root.path(), &two));
        // The set was saved on its Factory tab: no active tab. The restore
        // falls back to the oldest agent...
        let saved_active = None;
        let mut pane = pane_of(&[5, 8], 0);
        pane.active = restored_active(saved_active, &[], &[5, 8], &[8]).unwrap();
        assert_eq!(pane.active, 8);
        // ...then `make_pane_live` adds the tab (there is a run) and shows it.
        pane.add_factory_tab(20, false);
        assert!(factory_tab_first_shown(true, saved_active));
        pane.active = 20;
        assert_eq!(saved_active_of(&pane), None, "saved on it again");
        // Saved on another tab: that one stays.
        assert!(!factory_tab_first_shown(true, Some(8)));
    }

    #[test]
    fn first_open_of_a_factory_tasks_pane_shows_the_factory_tab() {
        // Nothing restored: `make_pane_live` opened a Shell (active), then
        // the Factory tab first, shown whatever was saved.
        let mut pane = pane_of(&[5], 5);
        pane.add_factory_tab(20, false);
        assert_eq!(pane.active, 5, "adding alone keeps the Shell");
        assert!(factory_tab_first_shown(false, None));
        assert!(factory_tab_first_shown(false, Some(5)));
    }

    /// The active tab `save_panes` would record for `pane` (every tab but
    /// the pinned one saved).
    fn saved_active_of(pane: &PaneSet) -> Option<u64> {
        let records: Vec<crate::panes_state::TabRecord> = pane
            .tabs
            .iter()
            .filter(|t| t.persisted())
            .map(|t| crate::panes_state::TabRecord {
                id: t.id,
                kind: crate::panes_state::TabRecordKind::Shell,
                title: String::new(),
            })
            .collect();
        saved_active(pane, &records)
    }

    #[test]
    fn factory_tab_gone_with_its_task() {
        use crate::workspace::factory_board::tests::task;
        let mut run_panes: HashMap<String, ui::factory_view::RunPane> = ["live", "archived", "deleted"]
            .into_iter()
            .map(|id| (id.to_string(), ui::factory_view::RunPane::new()))
            .collect();
        let tasks = [task("live", 1, false), task("archived", 1, true)];
        retain_task_run_panes(&mut run_panes, &tasks);
        assert_eq!(run_panes.keys().collect::<Vec<_>>(), ["live"]);
        // And it gets no tab again.
        assert!(!has_factory_run(Some(&tasks[1]), &[listed("archived")], true, || true));
        assert!(!has_factory_run(None, &[listed("deleted")], true, || true));
    }

    #[test]
    fn no_factory_tab_without_a_run() {
        use crate::workspace::factory_board::tests::task;
        let t = task("t", 1, false);
        assert!(!has_factory_run(Some(&t), &[], false, || false));
        assert!(!has_factory_run(Some(&t), &[listed("other")], false, || false));
        // Listed on the board, or loaded here (a run just started).
        assert!(has_factory_run(Some(&t), &[listed("t")], false, || false));
        assert!(has_factory_run(Some(&t), &[], true, || false));
        // Or in its run files, before the board has loaded.
        assert!(has_factory_run(Some(&t), &[], false, || true));
        // A live pane set of a task with no run is not given the tab.
        let panes = HashMap::from([(a2a_broker::task_member_pane_key("t", "repo/t"), pane_of(&[5], 5))]);
        assert!(factory_tab_wanted(&panes, |_| false).is_empty());
    }

    #[test]
    fn factory_tab_added_when_a_refresh_lists_a_run_for_an_open_task() {
        use crate::workspace::factory_board::tests::task;
        let tasks = [task("t", 1, false), task("u", 1, false), task("w", 1, false)];
        let t_key = a2a_broker::task_member_pane_key("t", "repo/t");
        let mut panes = HashMap::from([
            (t_key.clone(), pane_of(&[5], 5)),
            // `u` has a run but no pane: nothing (its tab comes when the set
            // is built). `w`'s pane is live but it has no run.
            (a2a_broker::task_member_pane_key("w", "repo/w"), pane_of(&[6], 6)),
            ("main:repo".to_string(), pane_of(&[7], 7)),
        ]);
        // The read lists a run another instance started for `t` (and `u`).
        let board = [listed("t"), listed("u")];
        let has_run = |id: &str| has_factory_run(tasks.iter().find(|t| t.id == id), &board, false, || false);
        assert_eq!(factory_tab_wanted(&panes, has_run), ["t"]);
        // Ensured, the next refresh asks for nothing.
        panes.get_mut(&t_key).unwrap().add_factory_tab(20, false);
        assert!(factory_tab_wanted(&panes, has_run).is_empty());
        assert_eq!(panes[&t_key].active, 5);
    }
}
