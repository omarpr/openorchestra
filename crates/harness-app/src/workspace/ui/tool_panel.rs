//! Right-hand tools panel: Files, Git, Review, Ports and Devices, picked
//! from the tools rail beside it.
//!
//! Files hosts Explorer (Zed `ProjectPanel`) and Search (harness project
//! find-in-files). Git hosts Zed's `GitPanel`. Review is the harness diff
//! surface. One column replaces the old left-dock + right-DIFF split.

use super::super::*;

impl HarnessWorkspace {
    /// The docked tools column: header + active surface.
    pub(crate) fn render_tool_panel(
        &self,
        hx: &HarnessTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = div().flex().flex_col();
        let panel = if self.tools_maximized {
            panel.flex_1().min_w_0()
        } else {
            panel.flex_none().w(px(self.diff_width_shown(window)))
        };
        panel
            .h_full()
            .min_h_0()
            .bg(hx.bg1)
            .border_l_1()
            .border_color(hx.border)
            .child(self.render_tool_header(hx, cx))
            .when(self.prefs.tool_tab == ToolTab::Files, |d| {
                d.child(self.render_files_sub_tab_strip(hx, cx))
            })
            .child(self.render_tool_body(hx, window, cx))
            .into_any_element()
    }

    /// The tools panel's header: the tool's name, the review actions while
    /// on Review with comments, maximize, then » to fold the panel. The
    /// tools rail picks the tool.
    fn render_tool_header(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.prefs.tool_tab;
        let review_count = if active == ToolTab::Review {
            self.resolve().map(|r| self.review.count(&r.key)).unwrap_or(0)
        } else {
            0
        };
        let maximized = self.tools_maximized;
        let maximize = div()
            .id("tools-maximize")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(22.0))
            .rounded_md()
            .text_sm()
            .text_color(if maximized { hx.accent } else { hx.tx2 })
            .cursor_pointer()
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .tooltip(tip(if maximized {
                "Restore the tools panel"
            } else {
                "Maximize the tools panel"
            }))
            .child(if maximized { "⤡" } else { "⤢" })
            .on_click(cx.listener(|ws, _, _, cx| {
                cx.stop_propagation();
                ws.toggle_tools_maximized(cx);
            }));
        let fold = div()
            .id("tools-fold")
            .role(gpui::Role::Button)
            .aria_label("Fold the tools panel")
            .size(px(22.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_color(hx.tx1)
            .cursor_pointer()
            .tooltip(tip(format!(
                "Fold the tools panel ({})",
                crate::shortcuts::global_label("cmd-shift-b")
            )))
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .child("»")
            .on_click(cx.listener(|ws, _, window, cx| {
                cx.stop_propagation();
                ws.toggle_diff(window, cx);
            }));

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(34.0))
            .px_3()
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .truncate()
                    .child(active.title()),
            )
            // Review's actions sit in the header so they don't take a row.
            .when(review_count > 0, |d| {
                d.child(self.render_review_bar(hx, review_count, cx))
            })
            .child(maximize)
            .child(fold)
    }

    /// Explorer | Search under the Files tool tab.
    fn render_files_sub_tab_strip(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.files_sub_tab;
        let mut strip = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(28.0))
            .px_2()
            .border_b_1()
            .border_color(hx.border);

        for (tab, label) in [
            (FilesSubTab::Explorer, "Explorer"),
            (FilesSubTab::Search, "Search"),
        ] {
            let selected = active == tab;
            strip = strip.child(
                div()
                    .id(gpui::SharedString::from(format!(
                        "files-sub-{}",
                        match tab {
                            FilesSubTab::Explorer => "explorer",
                            FilesSubTab::Search => "search",
                        }
                    )))
                    .flex()
                    .items_center()
                    .h(px(22.0))
                    .px_2()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(hx.surface).text_color(hx.tx0))
                    .when(!selected, |d| {
                        d.text_color(hx.tx2)
                            .hover(|h| h.bg(hx.surface_hover).text_color(hx.tx1))
                    })
                    .child(label)
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.set_files_sub_tab(tab, window, cx);
                    })),
            );
        }
        strip
    }

    pub(crate) fn set_files_sub_tab(
        &mut self,
        tab: FilesSubTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files_sub_tab = tab;
        self.prefs.tool_tab = ToolTab::Files;
        self.prefs.diff_open = true;
        match tab {
            FilesSubTab::Explorer => {
                let _ = self.ensure_service_workspace(window, cx);
                self.activate_hosted_tool_panel(ToolTab::Files, window, cx);
            }
            FilesSubTab::Search => {
                let _ = self.ensure_service_workspace(window, cx);
                self.ensure_project_search_ui(window, cx);
                if let Some(ui) = self.project_search.as_ref() {
                    window.focus(&ui.query.focus_handle(cx), cx);
                }
            }
        }
        self.save_prefs(cx);
        cx.notify();
    }

    fn render_tool_body(
        &self,
        hx: &HarnessTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.prefs.tool_tab {
            ToolTab::Review if self.prefs.diff_location == DiffLocation::Tab => div()
                .flex()
                .flex_col()
                .flex_1()
                .h_full()
                .items_center()
                .justify_center()
                .gap_2()
                .px_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(hx.tx1)
                        .child("Review is a center tab"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child("Open it from ＋, or switch Review location to Tools panel."),
                )
                .child(
                    div()
                        .id("tool-open-review-tab")
                        .mt_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(hx.surface)
                        .text_xs()
                        .text_color(hx.tx0)
                        .cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover))
                        .child("Open Review tab")
                        .on_click(cx.listener(|ws, _, window, cx| {
                            ws.open_tab(TabKind::Diff, window, cx);
                        })),
                )
                .child(self.review_overview_button(hx, cx))
                .into_any_element(),
            ToolTab::Review => {
                // Skip the inner review bar — actions are in the header.
                let width = self.tools_panel_width(window);
                self.render_diff_surface(hx, Some(width), false, cx)
            }
            ToolTab::Ports => self.render_ports_panel(hx, cx),
            ToolTab::Device => self.render_device_panel(hx, cx),
            ToolTab::Environment => self.render_environment_panel(hx, cx),
            ToolTab::Files if self.files_sub_tab == FilesSubTab::Search => {
                self.render_project_search_panel(hx, cx)
            }
            ToolTab::Files => self.render_hosted_panel::<project_panel::ProjectPanel>(
                hx,
                "Browse files from the tools panel",
                window,
                cx,
            ),
            ToolTab::Git => self.render_hosted_panel::<git_ui::git_panel::GitPanel>(
                hx,
                "Use git from the tools panel",
                window,
                cx,
            ),
        }
    }

    /// The width the tools panel is drawn at. Maximized it is whatever the
    /// two rails and the sidebar leave; derived from the viewport rather than
    /// measured, the same way `use_two_pane` decides from widths it already
    /// owns.
    pub(crate) fn tools_panel_width(&self, window: &Window) -> f32 {
        if !self.tools_maximized {
            return self.diff_width_shown(window);
        }
        let viewport = f32::from(window.viewport_size().width)
            - super::rail::LEFT_RAIL_W
            - super::rail::TOOL_RAIL_W;
        let sidebar = if self.prefs.sidebar_open {
            self.prefs.sidebar_width + SPLITTER_W
        } else {
            0.0
        };
        (viewport - sidebar).max(self.diff_width_shown(window))
    }

    /// The docked (not maximized) tools panel's drawn width: the saved width,
    /// clamped to what this window leaves ([`shown_diff_width`]).
    pub(crate) fn diff_width_shown(&self, window: &Window) -> f32 {
        crate::workspace::diff_rows::shown_diff_width(
            self.prefs.diff_width,
            f32::from(window.viewport_size().width),
            self.prefs.sidebar_width,
            self.prefs.sidebar_open,
        )
    }

    pub(crate) fn toggle_tools_maximized(&mut self, cx: &mut Context<Self>) {
        self.tools_maximized = !self.tools_maximized;
        cx.notify();
    }

    /// Render a Zed dock panel inside harness chrome, with docks kept closed.
    fn render_hosted_panel<P: workspace::Panel + 'static>(
        &self,
        hx: &HarnessTheme,
        empty_hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(hosted) = self.editor_workspace() else {
            return self
                .render_tool_empty(
                    hx,
                    empty_hint,
                    "The file tree and git panel load with the project workspace.",
                    cx,
                )
                .into_any_element();
        };

        // Keep Zed docks closed so the editor stays full-bleed; we host the
        // panel views ourselves in this column.
        hosted.update(cx, |ws, cx| {
            for dock in ws.all_docks() {
                if dock.read(cx).is_open() {
                    dock.update(cx, |dock, cx| dock.set_open(false, window, cx));
                }
            }
        });

        let Some(panel) = hosted.read(cx).panel::<P>(cx) else {
            return div()
                .flex()
                .flex_1()
                .h_full()
                .min_h_0()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(hx.tx2)
                .child("Loading…")
                .into_any_element();
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .size_full()
            .child(panel.clone())
            .into_any_element()
    }

    fn render_tool_empty(
        &self,
        hx: &HarnessTheme,
        title: &'static str,
        detail: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .items_center()
            .justify_center()
            .gap_2()
            .px_3()
            .child(div().text_sm().text_color(hx.tx1).child(title))
            .child(div().text_xs().text_color(hx.tx2).child(detail))
            .child(
                div()
                    .id("tool-open-editor")
                    .mt_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(hx.surface)
                    .text_xs()
                    .text_color(hx.tx0)
                    .cursor_pointer()
                    .hover(|d| d.bg(hx.surface_hover))
                    .child("Open editor")
                    .on_click(cx.listener(|ws, _, window, cx| {
                        ws.ensure_editor_workspace_quiet(window, cx);
                        cx.notify();
                    })),
            )
    }

    /// Dirty-file count for the current selection (sidebar git watch).
    pub(crate) fn selection_dirty_count(&self) -> usize {
        match &self.selection {
            Selection::Main(name) => self
                .data
                .repos
                .iter()
                .find(|r| &r.name == name)
                .map(|r| r.dirty)
                .unwrap_or(0),
            Selection::Worktree(id) => worktree_dirty(&self.data.tasks, &self.data.repos, id),
            Selection::Task { task_id, member_id } => {
                let Some(task) = self.data.tasks.iter().find(|t| &t.id == task_id) else {
                    return 0;
                };
                if let Some(mid) = member_id {
                    task.members
                        .iter()
                        .find(|m| &m.worktree_id == mid)
                        .map(|m| m.dirty)
                        .unwrap_or(0)
                } else {
                    task.dirty
                }
            }
        }
    }
}

/// Changed files in the worktree `id`. A task's worktree keeps its live
/// count on the task member, so that is looked up first; a plain worktree
/// (listed under Projects) keeps its own on its row. 0 when neither knows it.
pub(crate) fn worktree_dirty(tasks: &[crate::data::TaskView], repos: &[crate::data::RepoView], id: &str) -> usize {
    tasks
        .iter()
        .flat_map(|t| t.members.iter())
        .find(|m| m.worktree_id == id)
        .map(|m| m.dirty)
        .or_else(|| {
            repos
                .iter()
                .flat_map(|r| r.worktrees.iter())
                .find(|w| w.id == id)
                .map(|w| w.dirty)
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{RepoView, TaskMemberView, TaskView, WorktreeView};
    use std::path::PathBuf;

    fn worktree(id: &str, task_id: Option<&str>, dirty: usize) -> WorktreeView {
        WorktreeView {
            id: id.into(),
            name: id.into(),
            branch: id.into(),
            path: PathBuf::from(format!("/wt/{id}")),
            task_id: task_id.map(str::to_string),
            ahead: 0,
            behind: 0,
            dirty,
        }
    }

    fn repo(worktrees: Vec<WorktreeView>) -> RepoView {
        RepoView {
            name: "app".into(),
            repo_root: PathBuf::from("/repo/app"),
            head_branch: "main".into(),
            compare_ref: "origin/main".into(),
            ahead: 0,
            behind: 0,
            dirty: 0,
            worktrees,
        }
    }

    fn task(member_id: &str, dirty: usize) -> TaskView {
        TaskView {
            id: "t1".into(),
            name: "t1".into(),
            initials: "T".into(),
            color: 0,
            members: vec![TaskMemberView {
                worktree_id: member_id.into(),
                repo: "app".into(),
                repo_root: Some(PathBuf::from("/repo/app")),
                branch: "t1".into(),
                path: PathBuf::from(format!("/wt/{member_id}")),
                ahead: 0,
                behind: 0,
                dirty,
                is_home: true,
            }],
            dirty,
        }
    }

    #[test]
    fn a_plain_worktree_shows_its_own_changed_files() {
        let repos = [repo(vec![worktree("plain", None, 4)])];
        assert_eq!(worktree_dirty(&[], &repos, "plain"), 4);
    }

    #[test]
    fn a_task_worktree_takes_the_members_live_count_first() {
        // The row's own count can lag the member's; the member wins.
        let repos = [repo(vec![worktree("m1", Some("t1"), 1)])];
        assert_eq!(worktree_dirty(&[task("m1", 7)], &repos, "m1"), 7);
    }

    #[test]
    fn an_unknown_worktree_has_no_changed_files() {
        let repos = [repo(vec![worktree("plain", None, 4)])];
        assert_eq!(worktree_dirty(&[task("m1", 7)], &repos, "gone"), 0);
    }
}
