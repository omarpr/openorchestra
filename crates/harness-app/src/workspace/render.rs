//! The root `Render` impl that lays out the window, plus small shared
//! widgets (agent pill, CI summary, tool chips).

use super::factory_board::RowMarkDone;
use super::ui::rail::RailSection;
use crate::conductor::Look;
use super::*;

impl Focusable for HarnessWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HarnessWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The font-size pref scales the whole app, not only the code
        // surfaces: chrome text is rem-based (text_xs/text_sm), so scaling
        // the window's rem size rescales it all — the same mechanism zed's
        // setup_ui_font uses inside the hosted workspace. 13px ↦ the 16px
        // default rem. Fixed px dimensions (bar heights, panel widths) stay
        // fixed on purpose; text is what legibility needs.
        let scale = self.prefs.font_size.unwrap_or(13.0) / 13.0;
        window.set_rem_size(px(16.0 * scale));

        // A menu whose tab closed (or whose worktree is no longer selected)
        // has nothing to show: drop it rather than float an empty box.
        // Before the sync below, which hides the page while it is open.
        if let Some((tab_id, _)) = self.tab_context_menu
            && self.tab_context_item(tab_id).is_none()
        {
            self.tab_context_menu = None;
        }
        // The `✓ N finished` chip's menu once nothing on screen folds (its
        // tabs closed, or another worktree selected).
        if self.folded_tabs_menu.is_some() && self.folded_tabs_here().is_empty() {
            self.folded_tabs_menu = None;
        }
        // A Factory row menu whose page closed, or whose run left the board
        // or no longer offers it (retried elsewhere, the board reloaded).
        if let Some(m) = &self.factory_row_menu
            && (self.factory_view.is_none()
                || self
                    .factory_board
                    .iter()
                    .find(|e| e.run.id == m.run_id)
                    .is_none_or(|e| self.factory_row_mark_done(e) == RowMarkDone::None))
        {
            self.factory_row_menu = None;
        }

        // The stats popover gives way to any menu, dialog or screen that
        // opens while it shows (⌘, Settings, ⌘N, ⌘P's finder): it would
        // otherwise paint over Settings and the screens drawn before it.
        // Only the flag: the one opening has the keyboard, which closing
        // through `close_stats_popover` would pull back to the pane.
        if self.stats_popover && self.modal_open(cx) {
            self.stats_popover = false;
        }

        // Catch-all for every other way the visible tab changes (opening,
        // restoring, closing, file-tab sync, tools maximized, an overlay
        // opening or closing): the native page view must match what this
        // frame draws.
        self.sync_browser_views(window, cx);
        // Likewise the Device tab: it streams only while on screen.
        self.sync_device_visibility(window, cx);

        // Which task's Factory tab is on screen: one coming on is brought up
        // to date (its boxes made with this window) before it is drawn, and
        // the board refreshes while it, or the Factory page, shows.
        self.sync_factory_tab_shown(window, cx);

        let hx = theme(cx).clone();
        self.ensure_conductor(&hx, cx);
        self.ensure_indicator_ticker(cx);
        // The hosted zed Workspace's own actions (⌘P's ToggleFileFinder among
        // them) are attached here, at the root, not only around the File tab.
        // Since zed v1.2x `Workspace::render` no longer attaches them itself —
        // its MultiWorkspace wrapper does, and we host the Workspace without
        // one — so from a terminal, Review, or any non-file tab those actions
        // had no handler at all and ⌘P silently did nothing. The File tab's
        // inner wrapper still handles them first when it is focused.
        //
        // While the Editor tab is showing, the root must carry ITS actions,
        // not the service workspace's: `render_zed_modal` only draws the
        // Editor tab's finder then, so a root-level ⌘P (focus anywhere
        // outside the editor) used to open the service workspace's finder
        // invisibly — and that hidden finder then held focus, so ⌘P, ⌘C, ⌘V
        // and typing all looked dead until a click back into the text.
        let base = match self
            .active_ide_workspace()
            .or_else(|| self.editor_workspace())
        {
            Some(ws) => ws.update(cx, |w, cx| w.actions(div(), window, cx)),
            None => div(),
        };
        let mut root =
            base.relative()
                .track_focus(&self.focus_handle)
                .key_context("Harness")
                .flex()
                .flex_col()
                .size_full()
                .bg(hx.bg0)
                .font_family(hx.font_ui)
                .text_color(hx.tx0)
                .child(self.render_top_bar(&hx, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        // `h_full` alongside `flex_1`, the way zed's own containers
                        // pair them. flex_1 alone leaves the height *indefinite* in
                        // taffy's eyes: the div gets stretched to the right size,
                        // but percentage heights below it fall back to content
                        // size. zed's dock caches its panel as a childless leaf
                        // node, whose content height is zero — so the file tree
                        // laid out into a 239×0 box while every state probe read
                        // healthy. min_h_0 still allows shrinking.
                        .h_full()
                        .min_h_0()
                        // The left rail is always there; the list panel beside
                        // it folds. Folding hides the splitter too — a resize
                        // handle for a panel that isn't there is just a dead
                        // strip of chrome.
                        .child(self.render_left_rail(&hx, cx))
                        .when(self.prefs.sidebar_open, |d| {
                            d.child(self.render_sidebar(&hx, cx)).child(self.splitter(
                                &hx,
                                Drag::Sidebar,
                                cx,
                            ))
                        })
                        // The Factory view or the Workflows page takes the
                        // center's place, and the tool panel's too (prefs
                        // unchanged), so its graph gets the width; a
                        // maximized panel is hidden with it.
                        .when(self.factory_view.is_some(), |d| {
                            d.child(self.render_factory_view(&hx, window, cx))
                        })
                        .when(self.workflows_view.is_some(), |d| {
                            d.child(self.render_workflows_view(&hx, window, cx))
                        })
                        .when(self.schedules_view.is_some(), |d| {
                            d.child(self.render_schedules_view(&hx, cx))
                        })
                        .when(
                            !self.center_covered()
                                && !(self.prefs.diff_open && self.tools_maximized),
                            |d| d.child(self.render_center(&hx, window, cx)),
                        )
                        .when(self.prefs.diff_open && !self.center_covered(), |d| {
                            d.when(!self.tools_maximized, |d| {
                                d.child(self.splitter(&hx, Drag::DiffPanel, cx))
                            })
                            .child(self.render_tool_panel(&hx, window, cx))
                        })
                        // The tools rail is the row's last child, at the
                        // window's right edge; a center page hides it with
                        // the tools panel.
                        .when(!self.center_covered(), |d| {
                            d.child(self.render_tool_rail(&hx, cx))
                        }),
                )
                .children(self.render_zed_modal(cx))
                .children(self.render_conductor(&hx, window, cx))
                .children(self.render_toast(&hx, cx))
                // The settings overlay is the LAST child on purpose: gpui paints
                // siblings in order, so an overlay added before the content row
                // renders underneath it — "settings don't open" while the state
                // toggles perfectly. Absolute positioning takes it out of flow;
                // being last takes it to the top.
                // Stacking order depends on whether the requirements screen is
                // *blocking*, and getting this wrong is what made Settings look
                // broken: an informational preflight rendered last covered a
                // Settings the user had deliberately opened, backdrop and all, so
                // ⌘, appeared to do nothing.
                //
                // A blocking screen must win over everything — there is nothing
                // else worth interacting with. A dismissible one must not swallow
                // a deliberate action; it waits underneath and is still there when
                // Settings closes, because it has not been acknowledged yet.
                .when(
                    self.preflight_open && !crate::preflight::blocked(&self.preflight),
                    |d| d.child(self.render_preflight(&hx, cx)),
                )
                .when(self.settings_open, |d| {
                    d.child(self.render_settings(&hx, window, cx))
                })
                .when(
                    self.preflight_open && crate::preflight::blocked(&self.preflight),
                    |d| d.child(self.render_preflight(&hx, cx)),
                )
                // Drag tracking lives on the root so the pointer can leave the
                // 6px handle mid-drag without the resize stopping.
                .on_action(
                    cx.listener(|ws, _: &crate::CopyDiffSelection, _, cx| {
                        ws.copy_diff_selection(cx)
                    }),
                )
                .on_action(cx.listener(Self::focus_files_tool))
                .on_action(cx.listener(Self::focus_project_search))
                .on_action(cx.listener(Self::focus_git_tool))
                .on_action(cx.listener(Self::focus_review_tool))
                // The tab shortcuts act on what the user sees: with the
                // Factory view or the Workflows page open, ⌘W closes it, and
                // the ones that open or pick a tab close it first, landing
                // on the task's tabs.
                .on_action(cx.listener(|ws, _: &crate::NewTerminal, window, cx| {
                    ws.close_center_page(window, cx);
                    ws.open_tab(TabKind::Shell, window, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::NewEditor, window, cx| {
                    ws.close_center_page(window, cx);
                    ws.open_tab(TabKind::Editor, window, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::CloseTab, window, cx| {
                    log::debug!("CloseTab (root ⌘W)");
                    if ws.center_covered() {
                        ws.close_center_page(window, cx);
                        return;
                    }
                    let Some(r) = ws.resolve() else { return };
                    let Some(active) = ws.panes.get(&r.key).map(|p| p.active) else {
                        return;
                    };
                    ws.request_close_tab(active, window, cx);
                }))
                .on_action(cx.listener(|_, _: &crate::About, window, cx| {
                    cx.stop_propagation();
                    crate::update_check::show_about(window, cx);
                }))
                .on_action(cx.listener(|_, _: &crate::CheckForUpdates, window, cx| {
                    cx.stop_propagation();
                    crate::update_check::check_for_updates(window, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::FirstTimeChecks, _, cx| {
                    cx.stop_propagation();
                    ws.open_first_time_checks(cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::OpenSettings, window, cx| {
                    cx.stop_propagation();
                    ws.toggle_settings(window, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab1, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(0), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab2, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(1), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab3, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(2), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab4, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(3), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab5, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(4), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab6, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(5), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab7, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(6), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateTab8, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(Some(7), w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::ActivateLastTab, w, cx| {
                    ws.close_center_page(w, cx);
                    ws.activate_tab_at(None, w, cx)
                }))
                .on_action(cx.listener(|ws, _: &crate::NextTab, w, cx| {
                    cx.stop_propagation();
                    ws.close_center_page(w, cx);
                    ws.cycle_tab(true, w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::PreviousTab, w, cx| {
                    cx.stop_propagation();
                    ws.close_center_page(w, cx);
                    ws.cycle_tab(false, w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::NextWorktree, w, cx| {
                    cx.stop_propagation();
                    ws.cycle_worktree(true, w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::PreviousWorktree, w, cx| {
                    cx.stop_propagation();
                    ws.cycle_worktree(false, w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::NextWaitingAgent, w, cx| {
                    cx.stop_propagation();
                    ws.next_waiting_agent(w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::NewTask, w, cx| {
                    cx.stop_propagation();
                    ws.open_new_task(w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::ToggleSidebar, w, cx| {
                    cx.stop_propagation();
                    ws.toggle_sidebar(w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::ToggleTools, w, cx| {
                    cx.stop_propagation();
                    ws.toggle_diff(w, cx);
                }))
                .on_action(cx.listener(|ws, _: &crate::NewChat, window, cx| {
                    ws.close_center_page(window, cx);
                    ws.open_tab(TabKind::Chat, window, cx)
                }))
                // ⌘Q / menu quit routes through the keep-or-close-terminals prompt
                // instead of quitting outright. stop_propagation so the app-level
                // fallback `Quit` handler doesn't also fire and quit behind the
                // prompt's back.
                .on_action(cx.listener(|ws, _: &crate::Quit, _window, cx| {
                    cx.stop_propagation();
                    ws.request_quit(cx);
                }))
                .on_mouse_move(
                    cx.listener(|ws, ev: &MouseMoveEvent, window, cx| ws.drag_move(ev, window, cx)),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|ws, _: &MouseUpEvent, window, cx| {
                        ws.diff_selecting = false;
                        ws.conductor_drag_end(window, cx);
                        ws.end_drag(cx);
                    }),
                );

        if let Some(m) = &self.menu {
            let menu = m.clone();
            root = root.child(
                div()
                    .id("menu-backdrop")
                    // Occlude, not just catch clicks: without it the elements under
                    // an overlay still hover, and their tooltips show through it.
                    .occlude()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|ws, _, _, cx| {
                            ws.menu = None;
                            cx.notify();
                        }),
                    ),
            );
            root = root.child(self.render_context_menu(&hx, &menu, cx));
        }

        if self.stats_popover {
            root = root
                .child(
                    div()
                        .id("stats-popover-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, window, cx| ws.close_stats_popover(window, cx)),
                        ),
                )
                .child(self.render_stats_popover(&hx, cx));
        }

        if let Some((list, x, y)) = self.reorder_panel {
            root = root
                .child(
                    div()
                        .id("reorder-projects-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.reorder_panel = None;
                                cx.notify();
                            }),
                        ),
                )
                .child({
                    // A long list scrolls inside the panel instead of running
                    // off the window, and the whole panel stays on screen.
                    let win = window.viewport_size();
                    let list_max_h = (f32::from(win.height) * 0.6).min(420.0);
                    // Grouped, the Tasks list has a label row per project
                    // (shorter than a row, so counting it as one
                    // overestimates, which is safe).
                    let rows = match list {
                        ReorderList::Projects => self.data.repos.len(),
                        ReorderList::Tasks if self.prefs.tasks_grouped => {
                            let mut repos: Vec<&str> = self
                                .data
                                .tasks
                                .iter()
                                .filter(|t| t.members.len() == 1)
                                .map(|t| t.members[0].repo.as_str())
                                .collect();
                            repos.sort_unstable();
                            repos.dedup();
                            self.data.tasks.len() + repos.len()
                        }
                        ReorderList::Tasks => self.data.tasks.len(),
                    };
                    // The Tasks panel's Group by project switch is a row
                    // outside the scrolling list: one more row, past its cap.
                    let rem = f32::from(window.rem_size());
                    let (rows, fit_max_h) = match list {
                        ReorderList::Tasks => {
                            (rows + 1, list_max_h + REORDER_ROW_H * (rem / 16.0).max(1.0))
                        }
                        ReorderList::Projects => (rows, list_max_h),
                    };
                    let (x, y) = reorder_panel_origin(
                        (f32::from(x), f32::from(y)),
                        (f32::from(win.width), f32::from(win.height)),
                        rows,
                        fit_max_h,
                        rem,
                    );
                    self.render_reorder_panel(&hx, list, px(x), px(y), px(list_max_h), cx)
                });
        }

        if let Some((repo, x, y)) = self.project_menu.clone() {
            root = root
                .child(
                    div()
                        .id("project-menu-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.project_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                .child(self.render_project_menu(&hx, &repo, x, y, cx));
        }

        if let Some(draft) = self.comment_draft.clone() {
            root = root
                .child(
                    // Click outside saves and closes, so a comment is never
                    // lost by clicking away — the common accident.
                    div()
                        .id("comment-backdrop")
                        // Occlude, not just catch clicks: without it the elements under
                        // an overlay still hover, and their tooltips show through it.
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| ws.commit_comment(cx)),
                        ),
                )
                .child(self.render_comment_popover(&hx, &draft, window, cx));
        }

        if let Some(x) = self.tab_menu {
            root = root
                .child(
                    // Click-anywhere-else dismisses, same as the card menu.
                    div()
                        .id("tab-menu-backdrop")
                        // Occlude, not just catch clicks: without it the elements under
                        // an overlay still hover, and their tooltips show through it.
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.tab_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                // Kept inside the window: the menu opens at the button, and
                // with many tabs (or a narrow window) that is close enough to
                // the right edge for the menu to be cut off.
                .child({
                    const MENU_W: f32 = 190.0;
                    let max_left = f32::from(window.viewport_size().width) - MENU_W - 8.0;
                    let x = px(f32::from(x).min(max_left).max(8.0));
                    self.render_tab_menu(&hx, x, cx)
                });
        }

        if let Some((tab_id, x)) = self.tab_context_menu {
            root = root
                .child(
                    div()
                        .id("tab-context-menu-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.tab_context_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                .child({
                    const MENU_W: f32 = 220.0;
                    let max_left = f32::from(window.viewport_size().width) - MENU_W - 8.0;
                    let x = px(f32::from(x).min(max_left).max(8.0));
                    self.render_tab_context_menu(&hx, tab_id, x, cx)
                });
        }

        if let Some(x) = self.folded_tabs_menu {
            root = root
                .child(
                    div()
                        .id("folded-tabs-menu-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.folded_tabs_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                // Kept inside the window by the menu itself.
                .child(self.render_folded_tabs_menu(&hx, x, window, cx));
        }

        if let Some(m) = self.factory_row_menu.clone() {
            root = root
                .child(
                    div()
                        .id("factory-row-menu-backdrop")
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.factory_row_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                .child({
                    const MENU_W: f32 = 160.0;
                    let max_left = f32::from(window.viewport_size().width) - MENU_W - 8.0;
                    let x = px(f32::from(m.x).min(max_left).max(8.0));
                    self.render_factory_row_menu(&hx, &m.run_id, x, m.y, MENU_W, cx)
                });
        }

        if let Some(at) = self.diff_base_menu {
            root = root
                .child(
                    // Click-anywhere-else dismisses, same as the card menu.
                    div()
                        .id("diff-base-backdrop")
                        // Occlude, not just catch clicks: without it the elements under
                        // an overlay still hover, and their tooltips show through it.
                        .occlude()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, _, _, cx| {
                                ws.diff_base_menu = None;
                                cx.notify();
                            }),
                        ),
                )
                .child(self.render_diff_base_menu(&hx, at, cx));
        }

        if self.edit_prompt.is_some() {
            root = root.child(self.render_edit_prompt(&hx, cx));
        }

        if self.new_task.is_some() {
            self.sync_new_task_branch_placeholder(window, cx);
            root = root.child(self.render_new_task_dialog(&hx, window, cx));
        }

        if self.start_specialists.is_some() {
            root = root.child(self.render_start_specialists_dialog(&hx, cx));
        }

        if self.close_prompt.is_some() {
            root = root.child(self.render_close_prompt(&hx, cx));
        }
        // Under the removal prompt: its Remove… asks on top of the list.
        if let Some(dialog) = self.render_archived_projects(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(removal) = self.confirm_removal.clone() {
            root = root.child(self.render_removal_prompt(&hx, removal, cx));
        }
        if let Some(dialog) = self.render_ready_confirm(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(confirm) = self.confirm_script_pair.clone() {
            root = root.child(self.render_script_pair_prompt(&hx, confirm, cx));
        }
        if let Some(dialog) = self.render_merge_dialog(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_agent_activity(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_factory_reader(&hx, cx) {
            root = root.child(dialog);
        }
        // Under the end confirmation: its Delete… asks on top of the list.
        if let Some(dialog) = self.render_archived_tasks(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_end_confirm(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_hook_trust(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_env_consent(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_hooks_move(&hx, cx) {
            root = root.child(dialog);
        }
        if let Some(dialog) = self.render_device_shutdown_prompt(&hx, cx) {
            root = root.child(dialog);
        }
        root
    }
}

/// Repaint cadence for the sidebar indicators: ~15 fps is smooth for a 10px
/// spinner and a fraction of what a per-frame gpui animation would cost — the
/// whole chrome re-renders on every repaint, for as long as an agent works.
pub(crate) const INDICATOR_FRAME: Duration = Duration::from_millis(66);
/// One full spinner turn, and one breath of the waiting pulse.
pub(crate) const SPIN_PERIOD: f32 = 1.0;
pub(crate) const PULSE_PERIOD: f32 = 1.2;
pub(crate) const DOT_BLINK_PERIOD: f32 = 1.6;
pub(crate) const DOT_BLINK_DIM: f32 = 0.08;

/// Fade a dot from full opacity to its dimmest point and back.
pub(crate) fn dot_blink_opacity(t: f32) -> f32 {
    let phase = (t / DOT_BLINK_PERIOD).fract() * std::f32::consts::TAU;
    DOT_BLINK_DIM + (1.0 - DOT_BLINK_DIM) * (0.5 + 0.5 * phase.cos())
}

/// The low point of a running stage's breathing border.
pub(crate) const BORDER_BREATH_DIM: f32 = 0.35;

/// How strongly a running stage's border shows at `t` seconds: breathes
/// between `BORDER_BREATH_DIM` and full over `PULSE_PERIOD`, starting dim.
pub(crate) fn border_breath_opacity(t: f32) -> f32 {
    let phase = (t / PULSE_PERIOD).fract() * std::f32::consts::TAU;
    BORDER_BREATH_DIM + (1.0 - BORDER_BREATH_DIM) * (0.5 - 0.5 * phase.cos())
}

impl HarnessWorkspace {
    /// Seconds on the indicators' shared clock, so every spinner turns in step.
    pub(crate) fn anim_secs(&self) -> f32 {
        self.anim_clock.elapsed().as_secs_f32()
    }

    /// Re-read the working agents' transcripts for what they are doing, on
    /// the background executor (the conductor throttles the rounds), one
    /// round at a time.
    pub(crate) fn refresh_agent_activity(&mut self, cx: &mut Context<Self>) {
        if self.activity_reading {
            return;
        }
        let jobs = self.conductor.activity_jobs(std::time::Instant::now());
        if jobs.is_empty() {
            return;
        }
        self.activity_reading = true;
        cx.spawn(async move |view, cx| {
            let reads = cx
                .background_spawn(async move {
                    jobs.into_iter()
                        .map(crate::conductor::read_activity)
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = view.update(cx, |ws, cx| {
                ws.activity_reading = false;
                ws.conductor.apply_activity(reads);
                cx.notify();
            });
        })
        .detach();
    }

    /// Keep repainting while a sidebar indicator is animated.
    pub(crate) fn ensure_indicator_ticker(&mut self, cx: &mut Context<Self>) {
        let animating = |ws: &Self| {
            ws.agent_status.values().any(|s| matches!(s, AgentState::Running | AgentState::Waiting))
                || !ws.ending.is_empty()
                // A Review Overview tab spins while its review generates.
                || ws.panes.values().any(|pane| pane.tabs.iter().any(overview_running))
                || (ws.prefs.sidebar_open
                    && ws.prefs.rail_section == RailSection::Projects
                    && ws.data.repos.iter().any(|repo| {
                        !ws.prefs.collapsed.contains(&repo.name)
                            && std::iter::once(&repo.head_branch)
                                .chain(repo.worktrees.iter().map(|wt| &wt.branch))
                                .any(|branch| ws.branch_status(&repo.repo_root, branch)
                                    .is_some_and(|status| ci_summary(&status.checks) == Some(CheckStatus::Running)))
                    }))
                // The sidebar's A2A connectors: a message dot or flash in
                // flight, or a delegation pulsing while it is worked on.
                || ws.a2a_links.is_animating(ws.anim_secs())
                || ws.a2a_links.any_active()
                // The Factory view's running stage breathes its border.
                || ws.factory_run_running()
                // A task row's RUNNING pill for its factory stage spins.
                || ws.factory_any_running()
        };
        if self.indicator_ticking || !animating(self) {
            return;
        }
        self.indicator_ticking = true;
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(INDICATOR_FRAME).await;
                let keep = view
                    .update(cx, |ws, cx| {
                        // The spinners draw what each agent is doing: keep
                        // that fresh, conductor or not.
                        ws.refresh_agent_activity(cx);
                        let keep = animating(ws);
                        ws.indicator_ticking = keep;
                        cx.notify();
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }
}

/// In place of the agent pill while a row's worktree is being archived or
/// deleted: the same spinning arc, in grey, saying which.
pub(crate) fn busy_pill(hx: &HarnessTheme, label: &'static str, t: f32) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .bg(hx.surface2)
        .text_xs()
        .text_color(hx.tx1)
        .child(spin_arc(hx.tx1, tint(hx.tx2, 0.4), 10.0, t))
        .child(label)
}

/// The spinning arc every "working" indicator shares: `color` arc turning on a
/// faint full `track` ring, `size` px square. `t` is the shared animation
/// clock, so every spinner on screen turns in step.
pub(crate) fn spin_arc(color: gpui::Rgba, track: gpui::Rgba, size: f32, t: f32) -> gpui::Div {
    let angle = (t / SPIN_PERIOD).fract() * std::f32::consts::TAU;
    div()
        .flex_none()
        .relative()
        .size(px(size))
        .child(
            div()
                .absolute()
                .size_full()
                .rounded_full()
                .border_1()
                .border_color(track),
        )
        .child(
            gpui::svg()
                .absolute()
                .size_full()
                .path("icons/load_circle.svg")
                .text_color(color)
                .with_transformation(gpui::Transformation::rotate(gpui::radians(angle))),
        )
}

/// The agent state pill: RUNNING in accent while it works, WAITING in amber
/// while it waits on you (or asks you something mid-turn), led by the glyph
/// of what it is doing or waiting on ([`super::glyphs`]). `t` is the shared
/// animation clock in seconds.
///
/// Nothing at all at rest. Nearly every row is idle nearly all the time, so an
/// IDLE pill on each one was noise that also made RUNNING and WAITING — the
/// states worth a glance — harder to spot.
pub(crate) fn agent_pill(hx: &HarnessTheme, look: Look, t: f32) -> AnyElement {
    let Some(label) = agent_pill_label(look) else {
        return div().into_any_element();
    };
    let color = if look.needs_you() { hx.amber } else { hx.accent };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .bg(tint(color, 0.16))
        .text_xs()
        .text_color(color)
        .children(super::glyphs::activity_spinner(hx, look, 10.0, t))
        .child(label)
        .into_any_element()
}

/// The word on [`agent_pill`] for `look`; `None` at rest, which shows none.
pub(crate) fn agent_pill_label(look: Look) -> Option<&'static str> {
    match look {
        Look::Rest => None,
        look if look.needs_you() => Some("WAITING"),
        _ => Some("RUNNING"),
    }
}

/// [`agent_pill`] as an optional child: `None` at rest, so a row with a flex
/// gap doesn't spend one on an empty pill at its end.
pub(crate) fn agent_pill_opt(hx: &HarnessTheme, look: Look, t: f32) -> Option<AnyElement> {
    (look != Look::Rest).then(|| agent_pill(hx, look, t))
}

/// A task agent that should be running but is not. Same shape as
/// [`agent_pill`], muted (it is a state to act on, not an alarm); the caller
/// makes it clickable to restart.
pub(crate) fn stopped_pill(hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .bg(tint(hx.tx2, 0.14))
        .text_xs()
        .text_color(hx.tx2)
        .child(
            div()
                .size(px(7.0))
                .rounded_full()
                .border_1()
                .border_color(hx.tx2),
        )
        .child("STOPPED")
}

/// [`stopped_pill`] without its word: the hollow ring alone, for a stopped
/// agent nothing is waiting on. Its tooltip says what it is.
pub(crate) fn stopped_ring(hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(16.0))
        .rounded_full()
        .text_color(hx.tx2)
        .child(
            div()
                .size(px(7.0))
                .rounded_full()
                .border_1()
                .border_color(hx.tx2),
        )
}

/// The sidebar's row icons, as SVG asset paths. Real icons rather than text
/// glyphs: a `⌂` sits wherever the font's metrics put it, which was visibly
/// below the middle of its tile.
pub(crate) const ICON_MAIN_CHECKOUT: &str = "icons/oo/house.svg";
pub(crate) const ICON_WORKTREE: &str = "icons/git_branch.svg";

/// A sidebar row's leading icon tile (main checkout, worktree), coloured
/// by its agent: grey at rest, accent while running, amber with a breathing
/// glow while it waits on you. Colour only where it says something — at rest
/// every row is the same quiet grey, so the one that needs you stands out.
/// The glow breathes on the same clock and period as the WAITING pill's dot.
/// The state a row's tile shows: its agents' state, except that an agent
/// asking you something mid-turn (still "running" to its hook) waits on you,
/// as its pill says.
pub(crate) fn tile_state(state: AgentState, look: Look) -> AgentState {
    if look.needs_you() {
        AgentState::Waiting
    } else {
        state
    }
}

pub(crate) fn state_tile(
    hx: &HarnessTheme,
    icon: &'static str,
    state: AgentState,
    t: f32,
) -> gpui::Div {
    let (fg, tile) = match state {
        AgentState::Running => (
            hx.accent,
            div()
                .bg(tint(hx.accent, 0.22))
                .border_color(tint(hx.accent, 0.5)),
        ),
        AgentState::Waiting => {
            let phase = (t / PULSE_PERIOD).fract() * std::f32::consts::TAU;
            let level = 0.35 + 0.65 * (0.5 - 0.5 * phase.cos());
            (
                hx.amber,
                div()
                    .bg(tint(hx.amber, 0.2))
                    .border_color(tint(hx.amber, 0.6))
                    .shadow(vec![gpui::BoxShadow {
                        color: tint(hx.amber, 0.45 * level).into(),
                        offset: gpui::point(px(0.0), px(0.0)),
                        blur_radius: px(10.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }]),
            )
        }
        // Fill and outline come from the text colour, not a surface step: in
        // themes whose `surface2` is close to the sidebar's own colour, the
        // resting tile vanished and left a lone glyph.
        AgentState::Idle | AgentState::Unknown => (
            hx.tx1,
            div()
                .bg(tint(hx.tx2, 0.12))
                .border_color(tint(hx.tx2, 0.35)),
        ),
    };
    tile.size(px(24.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .child(
            gpui::svg()
                .size(px(14.0))
                .flex_none()
                .path(icon)
                .text_color(fg),
        )
}

/// The fill a selected sidebar row gets. An accent wash rather than the
/// neutral `surface` step plus a 1px accent edge: that pair barely showed
/// against the sidebar, and the edge read as part of the tree's guide line.
pub(crate) fn selected_row_bg(hx: &HarnessTheme) -> Rgba {
    tint(hx.accent, 0.2)
}

/// The hover fill for a selectable sidebar row: a faint accent wash, or a
/// stronger one on the selected row. Hover paints over the selected fill, and
/// the pointer is still on a row just after it's clicked — with a neutral
/// hover, the click showed grey instead of the selection and looked like it
/// had done nothing.
pub(crate) fn row_hover_bg(hx: &HarnessTheme, selected: bool) -> Rgba {
    tint(hx.accent, if selected { 0.26 } else { 0.09 })
}

/// A compact chip for the row's Git counts. Zero counts take no space.
pub(crate) fn git_counts(
    hx: &HarnessTheme,
    ahead: usize,
    behind: usize,
    dirty: usize,
) -> Option<gpui::Div> {
    let mut row = sidebar_chip(hx, hx.tx1).gap_1();
    for (count, icon, color, label) in [
        (ahead, "icons/arrow_up.svg", hx.green, "Commits ahead"),
        (behind, "icons/arrow_down.svg", hx.amber, "Commits behind"),
        (dirty, "icons/file_diff.svg", hx.amber, "Changed files"),
    ] {
        if count == 0 {
            continue;
        }
        row = row.child(
            div()
                .id(label)
                .flex()
                .items_center()
                .gap(px(2.0))
                .text_color(color)
                .tooltip(tip(format!("{label} · {count}")))
                .child(svg().path(icon).size(px(11.0)).text_color(color))
                .child(count.to_string()),
        );
    }
    (ahead > 0 || behind > 0 || dirty > 0).then_some(row)
}

pub(crate) fn sidebar_chip(hx: &HarnessTheme, color: Rgba) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .rounded_md()
        .px_1p5()
        .line_height(gpui::rems(0.95))
        .text_size(gpui::rems(0.68))
        .font_family(hx.font_mono)
        .whitespace_nowrap()
        .text_color(color)
        .bg(tint(color, 0.13))
}

pub(crate) fn ci_summary(checks: &[forge::CheckRun]) -> Option<CheckStatus> {
    if checks.iter().any(|c| c.status == CheckStatus::Fail) {
        Some(CheckStatus::Fail)
    } else if checks.iter().any(|c| c.status == CheckStatus::Running) {
        Some(CheckStatus::Running)
    } else if checks.iter().any(|c| c.status == CheckStatus::Pass) {
        Some(CheckStatus::Pass)
    } else {
        None
    }
}

/// How long a status toast stays up.
pub(crate) const NOTE_TTL: Duration = Duration::from_secs(6);

/// Whether the toast hides the browser page (ruling R11): a failure is
/// something the user has to see, so while one shows it counts as an
/// overlay. Info toasts stay under the page where they overlap it.
/// `failed` is the severity its producer gave (`set_error_note`), never read
/// from the text: a device named "Error Phone" pairing is still good news.
pub(crate) fn toast_hides_page(note: &str, failed: bool, showing: bool) -> bool {
    showing && !note.is_empty() && failed
}

impl HarnessWorkspace {
    /// A failure toast is on screen (see [`toast_hides_page`]).
    pub(crate) fn failure_toast_showing(&self) -> bool {
        toast_hides_page(&self.note, self.note_failed, self.note_at.is_some())
    }

    /// Show a status message as a toast. Replaces the old always-on bottom
    /// bar, which kept the last message on screen forever.
    pub(crate) fn set_note(&mut self, note: String) {
        self.set_note_as(note, false);
    }

    /// [`Self::set_note`] for something that went wrong: red, and it hides
    /// a browser page while it shows.
    pub(crate) fn set_error_note(&mut self, note: String) {
        self.set_note_as(note, true);
    }

    /// A toast whose severity the caller decides at run time.
    pub(crate) fn set_note_as(&mut self, note: String, failed: bool) {
        self.note = note;
        self.note_failed = failed;
        self.note_at = (!self.note.is_empty()).then(std::time::Instant::now);
    }

    /// Clear a toast that has been up for [`NOTE_TTL`]. Returns whether it did.
    pub(crate) fn expire_note(&mut self) -> bool {
        if self.note_at.is_some_and(|t| t.elapsed() >= NOTE_TTL) {
            self.note.clear();
            self.note_at = None;
            self.note_failed = false;
            return true;
        }
        false
    }

    /// The current status message, bottom-centre; click to dismiss.
    fn render_toast(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.note_at?;
        if self.note.is_empty() {
            return None;
        }
        let failed = self.note_failed;
        Some(
            div()
                .absolute()
                .bottom(px(20.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("toast")
                        .occlude()
                        .max_w(px(640.0))
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .bg(hx.surface2)
                        .border_1()
                        .border_color(if failed {
                            tint(hx.red, 0.6)
                        } else {
                            hx.border2
                        })
                        .shadow_lg()
                        .text_sm()
                        .text_color(if failed { hx.red } else { hx.tx0 })
                        .cursor_pointer()
                        .tooltip(tip("Dismiss"))
                        .on_click(cx.listener(|ws, _, _, cx| {
                            ws.note.clear();
                            ws.note_at = None;
                            ws.note_failed = false;
                            cx.notify();
                        }))
                        .child(self.note.clone()),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BORDER_BREATH_DIM, CheckStatus, PULSE_PERIOD, border_breath_opacity, ci_summary, toast_hides_page};

    #[test]
    fn border_breath_stays_between_dim_and_full_over_a_period() {
        assert!((border_breath_opacity(0.0) - BORDER_BREATH_DIM).abs() < 1e-5);
        assert!((border_breath_opacity(PULSE_PERIOD / 2.0) - 1.0).abs() < 1e-5);
        for i in 0..=48 {
            let o = border_breath_opacity(i as f32 * PULSE_PERIOD / 24.0);
            assert!((BORDER_BREATH_DIM - 1e-5..=1.0 + 1e-5).contains(&o), "{o}");
        }
    }

    #[test]
    fn only_a_showing_failure_toast_hides_the_page() {
        assert!(toast_hides_page("push failed: rejected", true, true));
        assert!(toast_hides_page("Couldn't archive ‘x’", true, true));
        // An info toast stays under the page (ruling R11).
        assert!(!toast_hides_page("archived ‘x’", false, true));
        // Severity comes from the producer, not the words: good news that
        // names an "Error Phone" stays under the page.
        assert!(!toast_hides_page("Paired ‘Error Phone’", false, true));
        // Expired or dismissed.
        assert!(!toast_hides_page("push failed: rejected", true, false));
        assert!(!toast_hides_page("", true, true));
    }

    #[test]
    fn ci_remains_running_after_some_checks_pass() {
        let build = forge::CheckRun {
            name: "build".into(),
            status: CheckStatus::Pass,
        };
        let mut test = forge::CheckRun {
            name: "test".into(),
            status: CheckStatus::Running,
        };
        assert_eq!(
            ci_summary(&[build.clone(), test.clone()]),
            Some(CheckStatus::Running)
        );
        test.status = CheckStatus::Pass;
        assert_eq!(ci_summary(&[build, test]), Some(CheckStatus::Pass));
    }
}
