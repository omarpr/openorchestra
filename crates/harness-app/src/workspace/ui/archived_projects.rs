//! Archived projects: the Archived panel's **Projects (N)** row opens this list
//! of the projects archived out of the sidebar, with a search box, in the
//! same dialog as the archived tasks & worktrees. Each row restores its project
//! or removes it from the list (its files stay on disk).

use super::super::*;
use super::archived_tasks::{row_action_id, row_button};

/// The open Archived projects list.
pub(crate) struct ArchivedProjectsDialog {
    query: Entity<Editor>,
    _query_sub: gpui::Subscription,
    /// Tab order and focus for the rows' buttons.
    focus: super::ModalFocus,
}

/// One archived project as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchivedProjectRow {
    pub(crate) root: PathBuf,
    /// Its folder's name.
    pub(crate) name: String,
}

/// The archived projects in `roots` whose folder name or path contains
/// `query` (any case), most recently archived first (archiving appends).
pub(crate) fn archived_project_rows(roots: &[PathBuf], query: &str) -> Vec<ArchivedProjectRow> {
    let query = query.trim().to_lowercase();
    roots
        .iter()
        .rev()
        .filter(|root| query.is_empty() || root.to_string_lossy().to_lowercase().contains(&query))
        .map(|root| ArchivedProjectRow {
            root: root.clone(),
            name: root
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.to_string_lossy().into_owned()),
        })
        .collect()
}

impl HarnessWorkspace {
    /// Open the Archived projects list, its search box focused.
    pub(crate) fn open_archived_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let query = cx.new(|cx| {
            let mut e = Editor::single_line(window, cx);
            e.set_placeholder_text("Search by name or folder…", window, cx);
            e
        });
        let _query_sub = cx.subscribe(&query, |_, _, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        window.focus(&query.focus_handle(cx), cx);
        self.archived_projects = Some(ArchivedProjectsDialog {
            query,
            _query_sub,
            focus: super::ModalFocus::new(cx),
        });
        cx.notify();
    }

    pub(crate) fn close_archived_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.archived_projects = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Escape or a click outside: the Remove confirmation, when it is up
    /// over the list, goes first.
    fn dismiss_archived_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_removal.is_some() {
            self.confirm_removal = None;
            cx.notify();
        } else {
            self.close_archived_projects(window, cx);
        }
    }

    /// The Archived projects dialog, when it is open.
    pub(crate) fn render_archived_projects(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.archived_projects.as_ref()?;
        let query_text = dialog.query.read(cx).text(cx);
        let rows = archived_project_rows(&self.archived_repos, &query_text);

        let search = div()
            .key_context("HarnessInput")
            .flex()
            .items_center()
            .h(px(30.0))
            .px_2()
            .rounded_md()
            .bg(hx.bg0)
            .border_1()
            .border_color(hx.border2)
            .text_sm()
            .child(dialog.query.clone());

        let mut list = div()
            .id("archived-projects-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.0))
            .overflow_y_scroll();
        if rows.is_empty() {
            let empty = if query_text.trim().is_empty() {
                "No archived projects."
            } else {
                "No archived project matches."
            };
            list = list.child(div().py_2().text_sm().text_color(hx.tx2).child(empty));
        }
        for row in rows {
            let key = row.root.to_string_lossy().into_owned();
            let restore_root = row.root.clone();
            let remove_root = row.root.clone();
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .hover(|d| d.bg(hx.surface))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(hx.tx0)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(row.name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(hx.tx2)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(row.root.display().to_string()),
                            ),
                    )
                    .child(
                        row_button(
                            hx,
                            row_action_id("archived-project-restore", &key),
                            "Restore",
                            true,
                            false,
                            Some(dialog.focus.control_focus(row_action_id("archived-project-restore", &key), cx)),
                        )
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                ws.restore_repo(restore_root.clone(), window, cx)
                            })),
                    )
                    .child(
                        row_button(
                            hx,
                            row_action_id("archived-project-remove", &key),
                            "Remove…",
                            true,
                            true,
                            Some(dialog.focus.control_focus(row_action_id("archived-project-remove", &key), cx)),
                        )
                            .tooltip(tip("Remove from this list (files stay on disk)"))
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                ws.request_removal(Removal::Archived(remove_root.clone()), cx)
                            })),
                    ),
            );
        }

        let title = "Archived projects";
        let card = dialog
            .focus
            .card(self.dialog_card(hx, title, cx).id("archived-projects-card"), title)
            .w(px(560.0))
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| {
                ws.dismiss_archived_projects(window, cx)
            }))
            .child(search)
            .child(list)
            .child(
                div().flex().justify_end().child(
                    super::dialogs::dialog_button(
                        hx,
                        "archived-projects-close",
                        "Close",
                        super::dialogs::Tone::Neutral,
                    )
                    .flex_none()
                    .px_4()
                    .on_click(cx.listener(|ws, _, window, cx| ws.close_archived_projects(window, cx))),
                ),
            )
            .child(dialog.focus.end());
        Some(self.dialog_backdrop(
            "archived-projects-backdrop",
            card,
            |ws, window, cx| ws.dismiss_archived_projects(window, cx),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(rows: &[ArchivedProjectRow]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn archived_projects_list_newest_first_and_filter() {
        let roots = vec![
            PathBuf::from("/code/old-app"),
            PathBuf::from("/work/Api"),
            PathBuf::from("/code/web"),
        ];
        assert_eq!(names(&archived_project_rows(&roots, "")), ["web", "Api", "old-app"]);
        // By name or by folder, any case; surrounding spaces ignored.
        assert_eq!(names(&archived_project_rows(&roots, "  aPI ")), ["Api"]);
        assert_eq!(names(&archived_project_rows(&roots, "/code")), ["web", "old-app"]);
        assert!(archived_project_rows(&roots, "nothing").is_empty());
    }
}
