//! `HarnessWorkspace::new`: load state from `~/.openorchestra`, start the
//! watchers, pollers and background loops, and restore the last session.

use super::*;

impl HarnessWorkspace {
    pub fn new(launch_hint: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let git = GitWorktrees::new(SystemRunner);

        // App-level state dir, independent of any repo.
        let data_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| launch_hint.clone())
            .join(".openorchestra");
        // Shown (and logged) with the other startup notes once the window is
        // up; the app carries on either way.
        let state_note = crate::state_files::securing_note(&data_dir);
        if state_note.is_none() {
            // What is below it, off the launch path.
            let _ = crate::state_files::repair_in_background(data_dir.clone());
        }
        let repos_path = data_dir.join("repos.json");
        let archived_path = data_dir.join("archived.json");
        let archived_repos = load_repos(&archived_path);
        let prefs_path = data_dir.join("prefs.json");
        let mut prefs = load_prefs(&prefs_path);
        // No page is open at launch: a rail left on Factories would show an
        // empty panel, so it starts on Tasks.
        prefs.rail_section = super::ui::rail::section_after_page_close(prefs.rail_section);
        crate::link_routing::set_routing_enabled(prefs.links_in_browser_tab);
        // Off the UI thread: it reads and writes in other tools' folders.
        crate::oo_skill::sync_in_background(prefs.teach_oo);
        crate::browser_pane::set_inspector_placement(prefs.inspector_placement);
        let panes_path = data_dir.join("panes.json");
        let mut panes_state = crate::panes_state::load(&panes_path);
        let has_tmux = crate::tmux::has_tmux();

        let mut repo_roots = load_repos(&repos_path);
        // Auto-add the launch dir if it's inside a git repo.
        if let Ok(root) = git.repo_root(&launch_hint)
            && !repo_roots.contains(&root)
        {
            repo_roots.push(root);
            save_repos(&repos_path, &repo_roots);
        }

        let (registry, task_store) = load_records(&data_dir);
        {
            let homes: Vec<(String, String)> = task_store
                .active()
                .filter_map(|t| {
                    t.home_member()
                        .map(|m| (t.id.clone(), m.worktree_id.clone()))
                })
                .collect();
            let n = crate::panes_state::migrate_task_pane_keys(&mut panes_state, &homes);
            if n > 0 {
                crate::panes_state::save(&panes_path, &mut panes_state);
                log::info!("migrated {n} legacy task pane keys to per-member keys");
            }
        }
        // Environments: a Start tab whose session died with tmux (a reboot)
        // must not come back as a plain shell titled Environment.
        let envs = super::environments::Envs::new(&data_dir);
        if has_tmux
            && !envs.store.records.is_empty()
            && super::environments::prune_dead_start_tabs(
                &mut panes_state,
                &envs.store,
                crate::tmux::try_live_sessions().as_deref(),
            )
        {
            crate::panes_state::save(&panes_path, &mut panes_state);
        }
        let manager = Manager::new(registry, git, data_dir.join("worktrees"));
        let data = WorkspaceData::build(
            manager.git(),
            &manager.registry,
            &task_store,
            &repo_roots,
            None,
        );

        let (poller, forge_rx) = Poller::spawn(
            Arc::new(GhCli::new()),
            data.forge_branches(),
            PollerConfig::default(),
        );

        // `GhCli::new` probes `gh --version`: on the watcher's thread, not
        // this one.
        let (pr_watcher, pr_watch_rx) =
            forge::PrWatcher::spawn_with(GhCli::new, Duration::from_secs(120));

        // One bus for every adapter's signal (§4.6). The sidebar pill, the
        // status bar, and the notifier each take their own subscription, so it
        // must fan out rather than work-steal.
        let bus = Bus::new();
        let status_rx = Some(bus.subscribe());
        let status_source = match StatusFileSource::new(bus.clone()) {
            Ok(mut source) => {
                for e in manager.registry.active() {
                    if let Err(err) = source.watch(&e.path, e.agent_kind.clone()) {
                        log::warn!("cannot watch {}: {err}", e.path.display());
                    }
                }
                // Main checkouts are first-class (D8 revised): watch each repo
                // root too, so an agent run on `main` drives the same status
                // pill and notifications a worktree does. The kind is a fallback
                // — status files self-identify their writer.
                for root in &repo_roots {
                    if let Err(err) = source.watch(root, AgentKind::default()) {
                        log::warn!("cannot watch main {}: {err}", root.display());
                    }
                }
                // A multi-project task's coordinator runs in the task folder,
                // not a worktree: watch it so its pill works from launch.
                let tasks_root = data_dir.join("tasks");
                for task in task_store
                    .active()
                    .filter(|t| super::coordinator::has_coordinator(t))
                {
                    let dir = worktrees::task_coordinator_dir(&tasks_root, &task.slug);
                    if let Err(err) = source.watch(&dir, task.agent_kind.clone()) {
                        log::warn!("cannot watch coordinator {}: {err}", dir.display());
                    }
                }
                Some(source)
            }
            Err(e) => {
                log::warn!("status watcher unavailable: {e}");
                None
            }
        };

        let (diff_watch, diff_dirty_rx) = crate::diff_watch::DiffWatcher::new();

        // Watched from the start, and retargeted by `refresh()` whenever the
        // repo list changes. Every repo is watched at once, unlike the diff
        // watch: a card for a repo you are not looking at is still on screen,
        // and a badge is only worth showing if it is current.
        let (mut git_watch, git_moved_rx) = crate::git_watch::GitWatcher::new();
        git_watch.watch_repos(&repo_roots);

        let selection = data
            .repos
            .first()
            .map(|r| Selection::Main(r.name.clone()))
            .unwrap_or_else(|| Selection::Main(String::new()));
        let new_target_repo = data
            .repos
            .first()
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let new_task_repos = if new_target_repo.is_empty() {
            Vec::new()
        } else {
            vec![new_target_repo.clone()]
        };
        let new_task_home = new_target_repo.clone();

        // The Device tab starts hidden; the first render shows it if it is on
        // screen (`sync_device_visibility`), which lists the devices at once.
        let mut device_tab = crate::devices::tab_state::DeviceTab::new();
        device_tab.preferred = prefs.device_udid.clone();
        device_tab.selected = prefs.device_udid.clone();
        let device_frame = prefs.device_frame;
        let _ = device_tab.on_hidden();
        #[cfg(target_os = "macos")]
        let (device_to_ui, mut device_from_stream) = futures::channel::mpsc::unbounded();

        let (a2a_inbox_tx, a2a_inbox_rx) =
            crossbeam_channel::unbounded::<a2a_broker::InboxDelivery>();

        let (factory, factory_warnings) =
            super::factory::FactoryState::load(&data_dir, task_store.tasks());
        let factory_warnings = startup_notes(state_note, factory_warnings);

        let mut this = Self {
            manager,
            task_store,
            data_dir: data_dir.clone(),
            data,
            repo_roots,
            repos_path,
            selection,
            panes: HashMap::new(),
            service_workspaces: HashMap::new(),
            ide_workspaces: HashMap::new(),
            finder_dismiss_sub: None,
            liveness_pending: false,
            preview_slot: None,
            tab_scroll: gpui::ScrollHandle::new(),
            tab_scrolled_to: std::cell::Cell::new(0),
            files_sub_tab: FilesSubTab::Explorer,
            project_search: None,
            diff: worktrees::Diff::default(),
            unified_diff: UnifiedDiff::default(),
            new_task_repos,
            new_task_home,
            expanded: std::collections::HashSet::new(),
            diff_focus: None,
            diff_groups: HashMap::new(),
            expanded_gaps: HashMap::new(),
            hooks_edit: None,
            legacy_hooks: Vec::new(),
            legacy_hooks_check: 0,
            legacy_notice_hidden: false,
            hooks_move: None,
            hooks_moving: Default::default(),
            agent_signal_open: Default::default(),
            diff_selection: None,
            diff_selecting: false,
            review: crate::diff_review::ReviewNotes::load(
                &crate::diff_review::ReviewNotes::path_in(&data_dir),
            ),
            review_path: crate::diff_review::ReviewNotes::path_in(&data_dir),
            comment_draft: None,
            clearing_review: false,
            settings_open: false,
            settings_focus: ui::ModalFocus::new(cx),
            remote_setup_focus: ui::ModalFocus::new(cx),
            remote_setup_refocus: std::cell::Cell::new(false),
            settings_section: SettingsSection::General,
            review_model_catalogs: Default::default(),
            // Probed once at startup; the screen opens below if this machine is
            // missing something that blocks, or if it has never been shown.
            preflight_open: false,
            preflight: Vec::new(),
            preflight_copied: None,
            preflight_agents: Vec::new(),
            preflight_tab: PreflightTab::Requirements,
            conductor: Default::default(),
            conductor_view: None,
            conductor_frames: None,
            conductor_frames_accent: None,
            conductor_ticking: false,
            conductor_hovered: false,
            conductor_drag: None,
            anim_clock: std::time::Instant::now(),
            indicator_ticking: false,
            activity_reading: false,
            titlebar_should_move: false,
            rebinding: None,
            md_preview: None,
            diff_gen: 0,
            diff_pending: false,
            pane_clock: 0,
            pending_agent_launches: Default::default(),
            panes_state,
            panes_path,
            has_tmux,
            edit: None,
            new_task: None,
            factory_view: None,
            task_run_panes: HashMap::new(),
            factory_tab_seen: None,
            factory_refresh: None,
            factory_locked_elsewhere: std::collections::HashSet::new(),
            workflows_view: None,
            schedules_view: None,
            factory_drafts: Default::default(),
            factory_board: Vec::new(),
            factory_snapshots: Default::default(),
            factory_archived: Default::default(),
            factory_load: Default::default(),
            factory_summary: Default::default(),
            factory_handle: cx.weak_entity(),
            factory_wanted: None,
            start_specialists: None,
            task_brokers: HashMap::new(),
            oo_token_slot: Default::default(),
            a2a_inbox_tx,
            a2a_pending_inject: HashMap::new(),
            a2a_held_panes: Default::default(),
            a2a_inflight: Default::default(),
            oo: None,
            oo_spawn_requests: Vec::new(),
            oo_spawn_card: None,
            oo_spawn_answering: Default::default(),
            oo_helpers: HashMap::new(),
            agent_activity: None,
            factory_reader: None,
            agent_activity_opens: 0,
            archived_restore_checks: 0,
            brief_pending: std::collections::HashSet::new(),
            missing_agents: Default::default(),
            restart_tried: Default::default(),
            continue_next_agent: false,
            a2a_links: Default::default(),
            new_target_repo,
            menu: None,
            project_menu: None,
            reorder_panel: None,
            stats_popover: false,
            stats_focus: cx.focus_handle(),
            tab_menu: None,
            tab_context_menu: None,
            folded_tabs_menu: None,
            factory_row_menu: None,
            diff_base_menu: None,
            browser_window_hidden: false,
            browser_save: None,
            blank_browser_shown: false,
            browser_history: cx.new(|_| {
                crate::browser_pane::BrowserHistory::new(data_dir.join("browser-history"))
            }),
            close_prompt: None,
            edit_prompt: None,
            ending: HashMap::new(),
            end_confirm: None,
            merge_dialog: None,
            archived_tasks: None,
            archived_projects: None,
            restoring_task: None,
            hook_trust: None,
            hook_trust_waiting: Vec::new(),
            env_consent: None,
            env_consent_waiting: Vec::new(),
            env_consent_focus: ui::ModalFocus::new(cx),
            envs,
            machine_form: Default::default(),
            note: String::new(),
            note_at: None,
            note_failed: false,
            forge_status: HashMap::new(),
            agent_status: HashMap::new(),
            remote: super::remote::RemoteRuntime::new(&data_dir),
            _poller: Some(poller),
            pr_watcher: Some(pr_watcher),
            pr_watch: HashMap::new(),
            pr_news_card: None,
            pr_news_sending: Default::default(),
            merging_prs: Default::default(),
            status_source,
            diff_watch,
            git_watch,
            status_pending: false,
            status_rerun: false,
            tools_maximized: false,
            push_state: None,
            push_armed: false,
            pushing: false,
            push_probe_pending: false,
            row_cache: Default::default(),
            binary_cache: Default::default(),
            syntax_cache: Default::default(),
            state_dir: data_dir.clone(),
            prefs,
            prefs_path,
            drag: None,
            bus,
            focus_handle: cx.focus_handle(),
            editor_host_focus: cx.focus_handle(),
            diff_surface_focus: cx.focus_handle(),
            diff_files_scroll: gpui::ScrollHandle::new(),
            resource: None,
            resource_history: crate::resource_monitor::History::new(RESOURCE_HISTORY),
            ports_sample: None,
            ports_seq_issued: 0,
            ports_seq_applied: 0,
            ports_gate: Default::default(),
            ports_sample_at: None,
            ports_scan_failed: false,
            ports_sort_menu: None,
            ports_sort_trigger_press: None,
            device_tab,
            device_screen: cx.new(|cx| {
                crate::workspace::ui::device_panel::DeviceScreen::new(device_frame, cx)
            }),
            device_shown: false,
            device_generation: 0,
            device_live: None,
            device_listing: false,
            device_listed: false,
            device_list_error: None,
            device_shot_in_flight: false,
            device_menu_open: false,
            device_menu_press: None,
            device_list: Default::default(),
            device_avd_inventory: Vec::new(),
            device_avd_list_error: None,
            device_boot_offer: None,
            device_booting: Default::default(),
            device_shutdown_confirm: None,
            device_control_in_flight: false,
            device_control_running: None,
            device_control_slow: false,
            device_control_ticket: 0,
            device_can_rotate: false,
            device_rotate_asking: false,
            device_adb: false,
            device_appearance: None,
            #[cfg(target_os = "macos")]
            device_worker: None,
            #[cfg(target_os = "macos")]
            device_frames: None,
            #[cfg(target_os = "macos")]
            device_side: Default::default(),
            #[cfg(target_os = "macos")]
            device_to_ui,
            archived_repos,
            archived_path,
            confirm_removal: None,
            ready_menu: false,
            ready_menu_press: None,
            ready_confirm: None,
            confirm_script_pair: None,
            script_pair_busy: false,
            factory,
            linear: Default::default(),
            github: Default::default(),
        };
        // Before the warnings, so a broken workflow file is the note left
        // on screen; each stall still raises its own alert.
        this.factory_announce_load_stalls(cx);
        this.factory_abort_rebases_left_on_load(cx);
        this.factory_sweep_pretrust(cx);
        this.linear_check_signed_in(cx);
        this.github_check_ready(cx);
        this.reload_factory_board(cx);
        if !factory_warnings.is_empty() {
            for warning in &factory_warnings {
                log::warn!("{warning}");
            }
            this.set_error_note(factory_warnings.join(" "));
        }
        // Appearance before panes: restore_tabs may open an Editor, which
        // constructs a hosted Workspace that observes window appearance and
        // reloads GlobalTheme from ThemeSettings. Sync ThemeSettings first so
        // that reload cannot swap the editor to One Light while chrome is dark.
        this.apply_appearance(cx);
        // Before any pane restores (and saves): which agent tabs are helpers.
        this.oo_helpers = oo_hub::helpers_in(&this.panes_state);
        // The hub first, so an agent the restore launches fresh gets its
        // `oo` token (a launched process can't take env afterwards).
        this.oo_start(window, cx);
        this.ensure_pane(window, cx);
        // After the selected pane restored: the hub drops tokens of agent
        // tabs that did not survive, so it needs to know which did.
        this.oo_after_restore(cx);
        // What this machine can actually do, probed off the UI thread so startup
        // does not stall waiting on up to nine CLI `--version` subprocesses.
        // Opens when something Required is missing (and then it cannot be
        // dismissed), or once on a first ever launch — but never for an optional
        // gap alone, because a screen that appears every morning because
        // rust-analyzer is absent is a screen nobody reads.
        cx.spawn(async move |view, cx| {
            let crate::preflight::Probe { checks, agents } = cx
                .background_spawn(async move {
                    let mut probe = crate::preflight::probe_all(crate::preflight::version_on_path, crate::preflight::gh_create_help);
                    crate::preflight::diagnose(&mut probe.agents);
                    probe
                })
                .await;
            view.update(cx, |ws, cx| {
                let short: Vec<&str> = checks
                    .iter()
                    .filter(|c| c.missing())
                    .map(|c| c.name)
                    .collect();
                let blocked = crate::preflight::blocked(&checks);
                log::info!(
                    "preflight: missing {short:?}, blocked={blocked}, seen_before={}",
                    ws.prefs.seen_preflight
                );
                ws.preflight = checks;
                ws.preflight_agents = agents;
                if blocked || !ws.prefs.seen_preflight {
                    ws.preflight_open = true;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        // The restored selection is set directly above, not through `select`,
        // so nothing created its Files/Git host: a window that reopened on the
        // Files or Git tab showed "Open editor" until something else forced it.
        // Do here what `select` does for every later selection.
        let _ = this.ensure_service_workspace(window, cx);
        // The cards were built without `git status` (see `WorkspaceData::build`);
        // fill their badges in off-thread.
        this.refresh_status_live(cx);
        // Projects whose setup scripts are still in their folder: the
        // sidebar offers to move them.
        this.check_legacy_hooks(cx);
        if this.prefs.diff_open
            && matches!(this.prefs.tool_tab, ToolTab::Files | ToolTab::Git)
            && this.files_sub_tab != FilesSubTab::Search
        {
            this.activate_hosted_tool_panel(this.prefs.tool_tab, window, cx);
        }
        this.recompute_diff(cx);
        // Phone remote: watch remote.json and start serving if it's enabled.
        this.remote_init(cx);
        // If no project/pane claimed focus (e.g. empty startup state), focus the
        // workspace root so global shortcuts and menu dispatch have an active node.
        if window.focused(cx).is_none() {
            window.focus(&this.focus_handle, cx);
        }

        // Browser tabs drop their native view while the window is minimized
        // or the app hidden (memory; the page reloads when shown). gpui
        // draws no frames for a hidden window, so `render`'s reconcile can't
        // see this; the visibility observer can.
        // An armed shortcut row records the next chord, ⌘W included. gpui
        // runs keymap actions before any key-down listener, so the capture
        // has to happen in an interceptor, which runs first.
        let rebind_ws = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            let _ = rebind_ws.update(cx, |ws, cx| {
                ws.capture_rebind_keystroke(&event.keystroke, window, cx)
            });
        })
        .detach();

        cx.observe_window_visibility(window, |ws, visibility, window, cx| {
            ws.window_visibility_changed(visibility, window, cx);
        })
        .detach();

        // Route the window's close button (red X) through the same
        // keep-or-close-terminals prompt as ⌘Q. `request_quit` returns whether
        // the app may close now: `false` holds the window open while the prompt
        // is up; `true` when there's nothing to ask (no sessions, or a
        // remembered choice) and the quit has already begun.
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            weak.update(cx, |ws, cx| ws.request_quit(cx))
                .unwrap_or(true)
        });

        // Notification "View" clicks: the platform delegate pushes worktree
        // ids; select them and front the app. Foreground actions activate the
        // app at the OS level already — cx.activate makes the dev-fallback
        // path behave the same.
        let nav_rx = crate::notifier::nav_rx();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                match nav_rx.try_recv() {
                    Ok(id) => {
                        let ok = view.update_in(cx, |ws, window, cx| {
                            if !id.is_empty() {
                                ws.navigate_to_alert(&id, window, cx);
                            }
                            cx.activate(true);
                        });
                        if ok.is_err() {
                            break;
                        }
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();

        // Local and dev links the platform wrapper routed (link_routing):
        // open each in a browser tab of the active worktree, or in the
        // default browser when no worktree is selected or its pane isn't
        // live. Taken once, so only
        // the first workspace drains.
        if let Some(mut routed) = crate::link_routing::take_routed_receiver() {
            cx.spawn_in(window, async move |view, cx| {
                use futures::StreamExt as _;
                while let Some(url) = routed.next().await {
                    let opened = view.update_in(cx, |ws, window, cx| {
                        let opened = ws.open_browser_tab(Some(url.clone()), window, cx).is_some();
                        // Usually already front (the click came from here).
                        if opened && !window.is_window_active() {
                            cx.activate(true);
                            window.activate_window();
                        }
                        opened
                    });
                    match opened {
                        Ok(true) => {}
                        Ok(false) => crate::link_routing::open_external_now(&url),
                        // The workspace is gone: this link goes out, and so
                        // does every one already queued behind it. Closing
                        // first sends later ones straight to the default
                        // browser (the platform's fallback for a failed
                        // send), then the buffer drains and the loop ends.
                        Err(_) => {
                            crate::link_routing::open_external_now(&url);
                            crate::link_routing::open_rest_externally(
                                &mut routed,
                                crate::link_routing::open_external_now,
                            )
                            .await;
                            break;
                        }
                    }
                }
            })
            .detach();
        }

        cx.spawn(async move |view, cx| {
            loop {
                match forge_rx.try_recv() {
                    Ok(update) => {
                        if view
                            .update(cx, |ws, cx| ws.apply_forge(update, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.is_empty() => {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await
                    }
                    Err(_) => break,
                }
            }
        })
        .detach();

        cx.spawn(async move |view, cx| {
            loop {
                match pr_watch_rx.try_recv() {
                    Ok(report) => {
                        if view
                            .update(cx, |ws, cx| ws.apply_pr_watch(report, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.is_empty() => {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await
                    }
                    Err(_) => break,
                }
            }
        })
        .detach();

        // A2A inbox → specialist agent tmux inject.
        cx.spawn(async move |view, cx| {
            loop {
                match a2a_inbox_rx.try_recv() {
                    Ok(delivery) => {
                        if view
                            .update(cx, |ws, cx| ws.deliver_a2a_inbox(delivery, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();

        // Factory runs: poll each running stage's result file and watch its
        // agent for a stall. Opening a stage's tab needs the window.
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                if view
                    .update_in(cx, |ws, window, cx| ws.factory_tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(window, async move |view, cx| {
            loop {
                if view
                    .update_in(cx, |ws, window, cx| ws.factory_schedules_tick(window, cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(5))
                    .await;
            }
        })
        .detach();

        if let Some(status_rx) = status_rx {
            cx.spawn_in(window, async move |view, cx| {
                loop {
                    match status_rx.try_recv() {
                        Ok(ev) => {
                            if view
                                .update_in(cx, |ws, window, cx| {
                                    ws.apply_agent(ev, window.is_window_active(), cx);
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(e) if e.is_empty() => {
                            cx.background_executor()
                                .timer(Duration::from_millis(400))
                                .await
                        }
                        Err(_) => break,
                    }
                }
            })
            .detach();
        }

        // Live diff refresh: a file changed under the selected root. The 250 ms
        // poll cadence is the debounce — a burst of edits in one agent turn
        // collapses to one recompute per tick, and the `diff_gen` guard drops
        // any overlap. State-preserving so an in-progress review is not reset.
        cx.spawn(async move |view, cx| {
            loop {
                match diff_dirty_rx.try_recv() {
                    Ok(_) => {
                        // Coalesce everything already queued this instant.
                        while diff_dirty_rx.try_recv().is_ok() {}
                        // The same edit that moved the diff moved the selected
                        // card's `~N`. Nothing else sees a plain unstaged write —
                        // it touches no git file — so this signal is the only way
                        // that badge tracks typing.
                        if view
                            .update(cx, |ws, cx| {
                                ws.refresh_diff_live(cx);
                                ws.refresh_status_live(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.is_empty() => {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await
                    }
                    Err(_) => break,
                }
            }
        })
        .detach();

        // Live sidebar badges: git moved under some repo's `.git`. Same drain
        // shape as the diff watch, and the 250 ms cadence is again the debounce
        // — a commit writes the index, a ref and often packed-refs, which is one
        // recompute here rather than three.
        cx.spawn(async move |view, cx| {
            loop {
                match git_moved_rx.try_recv() {
                    Ok(path) => {
                        log::debug!("git moved: {}", path.display());
                        let remote_updates: std::collections::HashSet<_> = std::iter::once(path)
                            .chain(git_moved_rx.try_iter())
                            .filter_map(|path| {
                                crate::git_watch::remote_tracking_repo(&path).map(Path::to_owned)
                            })
                            .collect();
                        if view
                            .update(cx, |ws, cx| {
                                // Cheap when nothing changed (it compares first).
                                // A repo's first `git worktree add` creates
                                // `.git/worktrees`, which needs a watch of its own.
                                let roots = ws.repo_roots.clone();
                                ws.git_watch.watch_repos(&roots);
                                if !remote_updates.is_empty() {
                                    for root in roots.iter().filter(|root| {
                                        remote_updates.contains(*root)
                                            || std::fs::canonicalize(root)
                                                .is_ok_and(|path| remote_updates.contains(&path))
                                    }) {
                                        ws.refresh_forge_repo(root);
                                    }
                                    cx.notify();
                                }
                                ws.refresh_status_live(cx);
                                // A commit or a push moves what the push control
                                // offers, and both land here.
                                ws.refresh_push_state(cx);
                                // And what the diff shows. The diff watcher skips
                                // `.git` by design, so a commit in the selected
                                // worktree — which moves HEAD and empties the
                                // working-tree diff without touching one tracked
                                // file — reached nothing: the panel kept listing
                                // files that were already committed. A checkout or
                                // a rebase is the same story with more files.
                                ws.refresh_diff_live(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.is_empty() => {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await
                    }
                    Err(_) => break,
                }
            }
        })
        .detach();

        // Toast expiry: a cheap once-a-second check that repaints only when a
        // message actually times out.
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if view
                    .update(cx, |ws, cx| {
                        if ws.expire_note() {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Backstop. The watches above cover every git event and the selected
        // worktree's edits; what neither sees is an agent writing files in a
        // worktree you are not viewing, which changes that card's `~N` without
        // touching git. Ten seconds is slow enough to be free on an idle app —
        // the recompute runs off-thread and repaints only when a number moved.
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                if view
                    .update(cx, |ws, cx| {
                        ws.refresh_status_live(cx);
                        ws.refresh_push_state(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Missing task agents. Which panes should run an agent is read on the
        // UI thread (cheap); asking tmux what is running happens off it.
        if has_tmux {
            cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    // Helpers' sessions aside: a running helper is not its
                    // pane's agent, and must not hide a dead one.
                    let Ok((expected, helpers)) = view.update(cx, |ws, _| {
                        (ws.task_panes_expecting_agents(), ws.oo_helpers.clone())
                    }) else {
                        break;
                    };
                    if expected.is_empty() {
                        continue;
                    }
                    let panes = cx
                        .background_spawn(async move { crate::tmux::pane_commands() })
                        .await;
                    let Some(panes) = panes else { continue };
                    let missing = crate::tmux::missing_agent_keys(
                        &expected,
                        &oo_hub::without_helper_sessions(panes.clone(), &helpers),
                    );
                    if view
                        .update(cx, |ws, cx| {
                            // What tmux showed for a pane as it turns STOPPED,
                            // so a report of a wrong one says why.
                            for key in missing.difference(&ws.missing_agents) {
                                log::info!(
                                    "agent of {key} marked stopped: {}",
                                    crate::tmux::describe_panes(key, &panes)
                                );
                            }
                            ws.set_missing_agents(missing, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        // Task environments: states, report files and pending auto-starts.
        // Cheap when nothing is open (`env_tick` returns at once).
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if view
                    .update_in(cx, |ws, window, cx| ws.env_tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Unstick agent pills. A status file left on waiting/running by a
        // process that died without writing "idle" (killed mid-dialog, crashed)
        // would show forever; every few seconds, drop any such pill whose pid is
        // gone. The probe is a couple of tiny file reads only when a non-terminal
        // pill exists, so an idle app does no work.
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                if view
                    .update(cx, |ws, cx| ws.reconcile_agent_liveness(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Sample openOrchestra's own CPU/memory footprint for the sidebar band.
        // The sysinfo refresh + tmux pane read run on a background thread; only
        // the (cheap, pure) attribution runs on the UI thread. The `System` is
        // reused across ticks so CPU figures are real deltas, not zeros.
        let sampler_has_tmux = has_tmux;
        cx.spawn(async move |view, cx| {
            let mut sys = sysinfo::System::new();
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let (returned, raw) = cx
                    .background_spawn(async move {
                        let mut sys = sys;
                        let raw = crate::resource_monitor::sample_once(&mut sys, sampler_has_tmux);
                        (sys, raw)
                    })
                    .await;
                sys = returned;
                if view
                    .update(cx, |ws, cx| ws.apply_resource(raw, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Listening ports for the tools rail's Ports count and the Ports tab.
        // Polls whenever no page covers the center (the rail shows the count
        // then), or a blank browser tab listing the task's servers shows
        // (`ports_needed`); `set_tool_tab` takes an immediate sample when the
        // Ports tab opens, and `sync_browser_views` when a blank tab shows.
        // The first pass runs without waiting, so a Ports tab restored open
        // at launch fills in at once rather than after a full interval.
        cx.spawn(async move |view, cx| {
            let mut first = true;
            loop {
                if !std::mem::take(&mut first) {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                }
                let Ok(visible) = view.read_with(cx, |ws, _| ws.ports_needed()) else {
                    break;
                };
                if !visible {
                    continue;
                }
                // A scan already running (a refresh): skip this tick.
                let Ok(started) = view.update(cx, |ws, _| {
                    ws.ports_gate.try_start(false).then(|| ws.next_ports_seq())
                }) else {
                    break;
                };
                let Some(seq) = started else {
                    // Still redraw: a sample can age past current meanwhile.
                    let _ = view.update(cx, |_, cx| cx.notify());
                    continue;
                };
                let started = std::time::Instant::now();
                let sample = cx
                    .background_spawn(async move { crate::ports::sample(sampler_has_tmux) })
                    .await;
                // `None`: the scan timed out; keep the last sample, retry next tick.
                if view
                    .update(cx, |ws, cx| ws.finish_ports_scan(seq, started, sample, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Booted simulators for the Device tool tab. Lists only while that tab
        // is on screen (`device_visible`: the window not minimised or hidden
        // either); `sync_device_visibility` lists at once when it appears.
        // Each tick also re-checks visibility (`device_poll`): gpui misses ⌘H
        // or minimise over an already covered window.
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(crate::workspace::ui::device_panel::DEVICE_POLL)
                    .await;
                let polled = view.update_in(cx, |ws, window, cx| ws.device_poll(window, cx));
                if polled.is_err() {
                    break;
                }
            }
        })
        .detach();

        // The picture's area changed size: an emulator streaming into it is
        // asked (debounced) for frames of that size.
        #[cfg(target_os = "macos")]
        cx.subscribe(
            &this.device_screen,
            |ws, _, side: &crate::workspace::ui::device_panel::ScreenSide, cx| {
                ws.on_device_screen_side(side.0, cx)
            },
        )
        .detach();

        // The Device tab's stream thread and stream report here: frames
        // (which redraw only the picture), failures, a device going away.
        #[cfg(target_os = "macos")]
        cx.spawn(async move |view, cx| {
            use futures::StreamExt as _;
            while let Some(msg) = device_from_stream.next().await {
                if view.update(cx, |ws, cx| ws.on_device_msg(msg, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Browsing history waits up to a second to be written, and a
        // Workflows draft up to half a second; every quit path writes
        // what's pending (`request_quit` does too, beside the tab save, for
        // the quits that go through it).
        cx.on_app_quit(|ws, cx| {
            ws.browser_history.update(cx, |h, _| h.flush());
            ws.flush_workflows_draft();
            if ws.factory_view.is_some() {
                ws.factory_note_seen(cx);
            }
            async {}
        })
        .detach();

        this
    }
}

/// The worktree registry and task store under `data_dir`, each empty when it
/// can't be read.
///
/// Read as saved. Launches used to turn every worktree no task owns into a
/// one-project task (`worktrees::migrate_worktrees_to_tasks`, for registries
/// from before tasks); now such a worktree is a project's plain worktree (a
/// PROJECTS row's `+`) and stays one, listed under its project.
fn load_records(data_dir: &Path) -> (Registry, TaskStore) {
    let reg_path = data_dir.join("registry.json");
    let registry = Registry::load(&reg_path).unwrap_or_else(|e| {
        log::warn!("registry load failed ({e}); starting empty");
        Registry::new_at(&reg_path)
    });
    let tasks_path = data_dir.join("tasks.json");
    let task_store = TaskStore::load(&tasks_path).unwrap_or_else(|e| {
        log::warn!("tasks load failed ({e}); starting empty");
        TaskStore::new_at(&tasks_path)
    });
    (registry, task_store)
}

/// The error notes a launch shows, joined into one: a state folder that
/// could not be made private comes first.
fn startup_notes(state_note: Option<String>, factory_warnings: Vec<String>) -> Vec<String> {
    state_note.into_iter().chain(factory_warnings).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use worktrees::{Avatar, WorktreeEntry};

    #[test]
    fn a_state_folder_that_cannot_be_made_private_raises_the_error_note() {
        let tmp = tempfile::tempdir().unwrap();
        // HOME is a file: nothing can be made inside it.
        let home = tmp.path().join("home");
        std::fs::write(&home, "").unwrap();
        let data_dir = home.join(".openorchestra");
        let note = crate::state_files::securing_note(&data_dir).expect("an error note");
        assert!(note.contains(&data_dir.display().to_string()), "{note}");
        assert!(!note.contains('\u{2014}'), "{note}");
        let shown = startup_notes(Some(note.clone()), vec!["a workflow did not load.".into()]);
        assert_eq!(shown.first(), Some(&note), "the state note is shown first");
        assert_eq!(shown.len(), 2);

        let fine = tmp.path().join("ok").join(".openorchestra");
        assert_eq!(crate::state_files::securing_note(&fine), None);
    }

    /// A project's plain worktree is still one after a relaunch: not turned
    /// into a one-project task under TASKS.
    #[test]
    fn a_plain_worktree_stays_task_less_across_launches() {
        let tmp = tempfile::tempdir().unwrap();
        let mut registry = Registry::new_at(tmp.path().join("registry.json"));
        registry
            .add(WorktreeEntry {
                id: "app/x".into(),
                repo: "app".into(),
                repo_root: tmp.path().join("app"),
                branch: "feat/x".into(),
                avatar: Avatar::from_slug("x"),
                name: "x".into(),
                task_slug: "x".into(),
                path: tmp.path().join("wt/app/x"),
                session_file: None,
                pr_number: None,
                created_at: "100".into(),
                archived: false,
                agent_kind: AgentKind::default(),
                task_id: None,
                archived_at: None,
            })
            .unwrap();
        registry.save().unwrap();

        let (registry, task_store) = load_records(tmp.path());
        assert_eq!(registry.get("app/x").unwrap().task_id, None);
        assert!(task_store.tasks().is_empty());
        assert!(!tmp.path().join("tasks.json").exists());
    }
}
