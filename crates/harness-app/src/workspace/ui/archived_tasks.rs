//! Archived tasks: the sidebar's **Archived tasks (N)** opens this list of
//! the tasks that were archived (their branches and records kept), with a
//! search box. Each row restores its task or deletes it for good.
//!
//! Whether a task can be restored is asked of git (`restore_block`), so it is
//! checked off the UI thread when the list opens, and again after a restore
//! fails or a task is deleted; render only reads the answers.

use super::super::factory_board::{display_stamp, local_offset_secs};
use super::super::lifecycle::EndKind;
use super::super::*;
use super::factory_view::now_secs;
use gpui::{ElementId, SharedString};
use worktrees::Task;

/// The open Archived tasks list.
pub(crate) struct ArchivedTasksDialog {
    query: Entity<Editor>,
    _query_sub: gpui::Subscription,
    /// Why each archived task can't be restored (`None`: it can), by task
    /// id, as the last check found. A task not in here is still being
    /// checked, and its Restore waits for the answer.
    blocks: HashMap<String, Option<(String, Option<String>)>>,
    /// Bumped by every check, so an older check's answer is dropped.
    check: u64,
}

/// What a blocked Restore says under its row, and the tooltip for it (the
/// full path, when the text shows only the folder's name).
pub(crate) fn restore_block_text(block: &worktrees::RestoreBlock) -> (String, Option<String>) {
    match block {
        worktrees::RestoreBlock::PathExists(path) => {
            let name = path
                .file_name()
                .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            (format!("Its folder {name} already exists"), Some(path.display().to_string()))
        }
        other => (other.to_string(), None),
    }
}

/// One archived task as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchivedRow {
    pub(crate) id: String,
    pub(crate) name: String,
    /// Its projects, comma-separated.
    pub(crate) repos: String,
    /// When it was archived, else (archived before that was recorded) when
    /// it was created, as the Factory list shows times.
    pub(crate) when: String,
}

/// The archived tasks in `tasks` whose name or project contains `query`
/// (any case), most recently archived first.
pub(crate) fn archived_rows(tasks: &[Task], query: &str) -> Vec<ArchivedRow> {
    archived_rows_at(tasks, query, now_secs(), local_offset_secs())
}

/// [`archived_rows`] at `now` (epoch seconds) in a zone `offset` seconds
/// from UTC.
fn archived_rows_at(tasks: &[Task], query: &str, now: u64, offset: i32) -> Vec<ArchivedRow> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<(u64, ArchivedRow)> = tasks
        .iter()
        .filter(|t| t.archived)
        .filter(|t| {
            query.is_empty()
                || t.name.to_lowercase().contains(&query)
                || t.members.iter().any(|m| m.repo.to_lowercase().contains(&query))
        })
        .map(|t| {
            let stamp = t.archived_at.as_deref().unwrap_or(&t.created_at);
            let row = ArchivedRow {
                id: t.id.clone(),
                name: t.name.clone(),
                repos: t
                    .members
                    .iter()
                    .map(|m| m.repo.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                when: display_stamp(stamp, now, offset),
            };
            // By number: as text, a shorter stamp would sort wrongly.
            (stamp.trim().parse().unwrap_or(0), row)
        })
        .collect();
    found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    found.into_iter().map(|(_, row)| row).collect()
}

/// A row's small button; a disabled one neither hovers nor clicks.
fn row_button(
    hx: &HarnessTheme,
    id: ElementId,
    label: impl Into<SharedString>,
    enabled: bool,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let (fg, hover) = if danger { (hx.tx1, hx.red) } else { (hx.tx0, hx.accent) };
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .flex()
        .items_center()
        .h(px(26.0))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(hx.border2)
        .bg(hx.surface)
        .text_xs()
        .text_color(fg)
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |d| d.border_color(hover).text_color(hover))
        })
        .when(!enabled, |d| d.opacity(0.45))
        .child(label)
}

impl HarnessWorkspace {
    /// How many archived tasks the sidebar entry counts.
    pub(crate) fn archived_task_count(&self) -> usize {
        self.task_store.archived().count()
    }

    /// Open the Archived tasks list, its search box focused, and check what
    /// can be restored.
    pub(crate) fn open_archived_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let query = cx.new(|cx| {
            let mut e = Editor::single_line(window, cx);
            e.set_placeholder_text("Search by name or project…", window, cx);
            e
        });
        let _query_sub = cx.subscribe(&query, |_, _, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        window.focus(&query.focus_handle(cx), cx);
        self.archived_tasks = Some(ArchivedTasksDialog {
            query,
            _query_sub,
            blocks: HashMap::new(),
            check: 0,
        });
        self.check_restore_blocks(cx);
        cx.notify();
    }

    pub(crate) fn close_archived_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.archived_tasks = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Escape or a click outside: the Delete confirmation, when it is up
    /// over the list, goes first.
    fn dismiss_archived_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.end_confirm.is_some() {
            self.cancel_end(cx);
        } else {
            self.close_archived_tasks(window, cx);
        }
    }

    /// Ask git, off the UI thread, why each archived task can't be restored;
    /// the open list shows the answers. Reads only: the copies it checks are
    /// never saved.
    pub(crate) fn check_restore_blocks(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.archived_tasks.as_mut() else {
            return;
        };
        dialog.check = dialog.check.wrapping_add(1);
        let check = dialog.check;
        let tasks: Vec<Task> = self.task_store.archived().cloned().collect();
        let registry = self.manager.registry.clone();
        let root = self.data_dir.join("worktrees");
        cx.spawn(async move |this, cx| {
            let blocks = cx
                .background_spawn(async move {
                    let manager = Manager::new(registry, GitWorktrees::new(SystemRunner), root);
                    tasks
                        .iter()
                        .map(|t| {
                            let block = worktrees::restore_block(&manager, t).map(|b| restore_block_text(&b));
                            (t.id.clone(), block)
                        })
                        .collect::<HashMap<_, _>>()
                })
                .await;
            this.update(cx, |ws, cx| {
                if let Some(dialog) = ws.archived_tasks.as_mut().filter(|d| d.check == check) {
                    dialog.blocks = blocks;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The Archived tasks dialog, when it is open.
    pub(crate) fn render_archived_tasks(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.archived_tasks.as_ref()?;
        let query_text = dialog.query.read(cx).text(cx);
        let rows = archived_rows(self.task_store.tasks(), &query_text);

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
            .id("archived-tasks-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.0))
            .overflow_y_scroll();
        if rows.is_empty() {
            let empty = if query_text.trim().is_empty() {
                "No archived tasks."
            } else {
                "No archived task matches."
            };
            list = list.child(div().py_2().text_sm().text_color(hx.tx2).child(empty));
        }
        for (ix, row) in rows.into_iter().enumerate() {
            let checked = dialog.blocks.get(&row.id);
            let reason = checked.cloned().flatten();
            let restoring = self.restoring_task.as_deref() == Some(row.id.as_str());
            let deleting = self.ending.get(&row.id) == Some(&EndKind::Delete);
            let asking = self.end_confirm.as_ref().is_some_and(|c| c.plan.id == row.id);
            let can_restore = checked.is_some_and(Option::is_none)
                && self.restoring_task.is_none()
                && !self.ending.contains_key(&row.id)
                && !asking;
            let can_delete = !restoring && !self.ending.contains_key(&row.id);
            let restore_id = row.id.clone();
            let delete_id = row.id.clone();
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
                                    .child(format!("{} · {}", row.repos, row.when)),
                            )
                            .when_some(reason, |d, reason| {
                                let (text, full) = reason;
                                let line = div()
                                    .id(("archived-task-block", ix))
                                    .text_xs()
                                    .text_color(hx.amber)
                                    .child(text);
                                d.child(match full {
                                    Some(full) => line.tooltip(tip(full)),
                                    None => line,
                                })
                            }),
                    )
                    .child(
                        row_button(
                            hx,
                            ("archived-task-restore", ix).into(),
                            if restoring { "Restoring…" } else { "Restore" },
                            can_restore,
                            false,
                        )
                        .when(can_restore, |d| {
                            d.on_click(cx.listener(move |ws, _, window, cx| {
                                ws.restore_task_action(restore_id.clone(), window, cx)
                            }))
                        }),
                    )
                    .child(
                        row_button(
                            hx,
                            ("archived-task-delete", ix).into(),
                            if deleting { "Deleting…" } else { "Delete…" },
                            can_delete,
                            true,
                        )
                        .when(can_delete, |d| {
                            d.on_click(cx.listener(move |ws, _, window, cx| {
                                ws.request_end(delete_id.clone(), EndKind::Delete, window, cx)
                            }))
                        }),
                    ),
            );
        }

        let card = self
            .dialog_card(hx, "Archived tasks", cx)
            .w(px(560.0))
            .key_context("HarnessModal")
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| {
                ws.dismiss_archived_tasks(window, cx)
            }))
            .child(search)
            .child(list)
            .child(
                div().flex().justify_end().child(
                    super::dialogs::dialog_button(
                        hx,
                        "archived-tasks-close",
                        "Cancel",
                        super::dialogs::Tone::Neutral,
                    )
                    .flex_none()
                    .px_4()
                    .on_click(cx.listener(|ws, _, window, cx| ws.close_archived_tasks(window, cx))),
                ),
            );
        Some(self.dialog_backdrop(
            "archived-tasks-backdrop",
            card,
            |ws, window, cx| ws.dismiss_archived_tasks(window, cx),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use worktrees::TaskMember;

    fn task(id: &str, repos: &[&str], created: &str, archived_at: Option<&str>) -> Task {
        Task {
            id: id.into(),
            name: id.into(),
            slug: id.into(),
            home_repo: repos[0].into(),
            members: repos
                .iter()
                .map(|r| TaskMember {
                    repo: (*r).into(),
                    worktree_id: format!("{r}/{id}"),
                    path: PathBuf::from(format!("/wt/{r}/{id}")),
                    branch: format!("feat/{id}"),
                })
                .collect(),
            agent_kind: AgentKind::default(),
            created_at: created.into(),
            archived: true,
            archived_at: archived_at.map(Into::into),
        }
    }

    #[test]
    fn restore_block_text_shows_the_folder_name_and_tips_the_path() {
        let block = worktrees::RestoreBlock::PathExists(PathBuf::from("/wt/repo/my-task"));
        assert_eq!(
            restore_block_text(&block),
            (
                "Its folder my-task already exists".to_string(),
                Some("/wt/repo/my-task".to_string())
            )
        );
        let gone = worktrees::RestoreBlock::BranchGone("feat/x".into());
        assert_eq!(restore_block_text(&gone), (gone.to_string(), None));
    }

    fn ids(rows: &[ArchivedRow]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn archived_rows_sort_newest_first_and_filter() {
        // 2025-11-26 10:00 UTC.
        let now = 1_764_151_200;
        let mut live = task("Live", &["app"], "1764000000", None);
        live.archived = false;
        let tasks = vec![
            // Archived long ago, created recently: archived time wins.
            task("Old", &["app"], "1764140000", Some("1700000000")),
            live,
            // Archived before archived_at existed: its creation is used.
            task("Legacy", &["Api", "web"], "1764100000", None),
            // Archived this morning.
            task("Fresh", &["web"], "900", Some("1764147600")),
            // In 2001: after 1_7… as text, before it as a number.
            task("Ancient", &["app"], "900", Some("999999999")),
        ];
        let rows = archived_rows_at(&tasks, "", now, 0);
        assert_eq!(ids(&rows), ["Fresh", "Legacy", "Old", "Ancient"], "live tasks are left out");
        assert_eq!(rows[0].when, "9:00am");
        assert_eq!(rows[1].repos, "Api, web");
        assert_eq!(rows[1].when, "Nov 25, 7:46pm");
        assert_eq!(rows[2].when, "Nov 14 2023, 10:13pm");

        // By name or by project, any case; surrounding spaces ignored.
        assert_eq!(ids(&archived_rows_at(&tasks, "  oLD ", now, 0)), ["Old"]);
        assert_eq!(ids(&archived_rows_at(&tasks, "API", now, 0)), ["Legacy"]);
        assert_eq!(ids(&archived_rows_at(&tasks, "web", now, 0)), ["Fresh", "Legacy"]);
        assert!(archived_rows_at(&tasks, "live", now, 0).is_empty());
        assert!(archived_rows_at(&tasks, "nothing", now, 0).is_empty());
    }
}
