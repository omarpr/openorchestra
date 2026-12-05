//! Archived tasks & worktrees: the Archived panel's **Tasks & worktrees (N)** row opens this list of the tasks
//! and projects' plain worktrees that were archived (their branches and
//! records kept), with a search box. Each row restores its task or worktree
//! or deletes it for good.
//!
//! Whether one can be restored is asked of git (`restore_block`,
//! `worktree_restore_block`), so it is checked off the UI thread when the
//! list opens, and again after a restore fails or one is deleted; render
//! only reads the answers.

use super::super::factory_board::{display_stamp, local_offset_secs};
use super::super::lifecycle::EndKind;
use super::super::*;
use super::factory_view::now_secs;
use gpui::{ElementId, SharedString};
use worktrees::{Task, WorktreeEntry};

/// The open Archived list (archived tasks and plain worktrees).
pub(crate) struct ArchivedTasksDialog {
    query: Entity<Editor>,
    _query_sub: gpui::Subscription,
    /// Why each archived task or plain worktree can't be restored (`None`:
    /// it can), by task id or worktree id (they never clash: a worktree's
    /// has a `/`), as the last check found. One not in here is still being
    /// checked, and its Restore waits for the answer.
    blocks: HashMap<String, Option<(String, Option<String>)>>,
    /// The last check's number (`archived_restore_checks`, which outlives
    /// the list), so an older check's answer is dropped, even one from an
    /// earlier open.
    check: u64,
    /// Tab order and focus for the rows' buttons.
    focus: super::ModalFocus,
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

/// Why an archived task or plain worktree can't be restored now, without
/// asking git: a project it needs (`needed`: `(repo name, repo root)`) is
/// not one of the sidebar's (`listed`), so it would come back under
/// nothing. `None`: every one is listed.
pub(crate) fn missing_project<'a>(
    needed: impl IntoIterator<Item = (&'a str, &'a Path)>,
    listed: &[PathBuf],
) -> Option<String> {
    needed
        .into_iter()
        .find(|(_, root)| !listed.iter().any(|l| l == root))
        .map(|(repo, _)| format!("Its project {repo} isn't in the sidebar"))
}

/// Why Restore of an archived `kind` is off for want of a sidebar project
/// ([`missing_project`]): a plain worktree's row lives under its project,
/// so it would come back under nothing. A task is listed under TASKS
/// whatever its projects, so it never is.
pub(crate) fn restore_blocked_by_project<'a>(
    kind: ArchivedKind,
    needed: impl IntoIterator<Item = (&'a str, &'a Path)>,
    listed: &[PathBuf],
) -> Option<String> {
    match kind {
        ArchivedKind::Task => None,
        ArchivedKind::Worktree => missing_project(needed, listed),
    }
}

/// What an Archived row is: a task, or a project's plain worktree (no task).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchivedKind {
    Task,
    Worktree,
}

/// One archived task or plain worktree as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchivedRow {
    pub(crate) kind: ArchivedKind,
    /// The task's id, or the worktree's registry id.
    pub(crate) id: String,
    pub(crate) name: String,
    /// Its projects, comma-separated.
    pub(crate) repos: String,
    /// When it was archived, else (archived before that was recorded) when
    /// it was created, as the Factory list shows times.
    pub(crate) when: String,
}

/// The archived plain worktrees in `entries`: archived, and no task's.
pub(crate) fn archived_plain_worktrees(entries: &[WorktreeEntry]) -> impl Iterator<Item = &WorktreeEntry> {
    entries.iter().filter(|e| e.archived && e.task_id.is_none())
}

/// The archived tasks in `tasks` and archived plain worktrees in `entries`
/// whose name or project contains `query` (any case), most recently
/// archived first.
pub(crate) fn archived_rows(tasks: &[Task], entries: &[WorktreeEntry], query: &str) -> Vec<ArchivedRow> {
    archived_rows_at(tasks, entries, query, now_secs(), local_offset_secs())
}

/// [`archived_rows`] at `now` (epoch seconds) in a zone `offset` seconds
/// from UTC.
fn archived_rows_at(
    tasks: &[Task],
    entries: &[WorktreeEntry],
    query: &str,
    now: u64,
    offset: i32,
) -> Vec<ArchivedRow> {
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
                kind: ArchivedKind::Task,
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
    // A plain worktree goes by when it was archived, or (archived before
    // that was stamped) by its creation, as a task does.
    found.extend(
        archived_plain_worktrees(entries)
            .filter(|e| {
                query.is_empty()
                    || e.name.to_lowercase().contains(&query)
                    || e.repo.to_lowercase().contains(&query)
            })
            .map(|e| {
                let stamp = e.archived_at.as_deref().unwrap_or(&e.created_at);
                let row = ArchivedRow {
                    kind: ArchivedKind::Worktree,
                    id: e.id.clone(),
                    name: e.name.clone(),
                    repos: e.repo.clone(),
                    when: display_stamp(stamp, now, offset),
                };
                (stamp.trim().parse().unwrap_or(0), row)
            }),
    );
    found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    found.into_iter().map(|(_, row)| row).collect()
}

/// A row's small button; a disabled one neither hovers nor clicks.
/// A row action's element id, keyed by what the row is (`key`: a task id,
/// a worktree id or a project's folder), not by its place in the filtered
/// list. A filter edit while the mouse is down then can't move the release
/// onto a different row's button.
pub(super) fn row_action_id(action: &'static str, key: &str) -> ElementId {
    ElementId::Name(format!("{action}:{key}").into())
}

/// A row's action button. An enabled one with `focus` is a Tab stop in its
/// dialog (Enter or Space presses it), drawn like its hover while focused
/// from the keyboard.
pub(super) fn row_button(
    hx: &HarnessTheme,
    id: ElementId,
    label: impl Into<SharedString>,
    enabled: bool,
    danger: bool,
    focus: Option<gpui::FocusHandle>,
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
        .when_some(focus.filter(|_| enabled), |d, focus| {
            d.track_focus(&focus)
                .focus_visible(move |d| d.border_color(hover).text_color(hover))
        })
        .child(label)
}

impl HarnessWorkspace {
    /// Why archived plain worktree `id` can't be restored now: its project
    /// is not in the sidebar ([`restore_blocked_by_project`]; never for a
    /// task).
    pub(crate) fn restore_missing_project(&self, kind: ArchivedKind, id: &str) -> Option<String> {
        let entries: Vec<&WorktreeEntry> = match kind {
            ArchivedKind::Task => Vec::new(),
            ArchivedKind::Worktree => self.manager.registry.get(id).into_iter().collect(),
        };
        restore_blocked_by_project(
            kind,
            entries.iter().map(|e| (e.repo.as_str(), e.repo_root.as_path())),
            &self.repo_roots,
        )
    }

    /// How many archived tasks and plain worktrees the sidebar entry counts.
    pub(crate) fn archived_count(&self) -> usize {
        self.task_store.archived().count()
            + archived_plain_worktrees(self.manager.registry.entries()).count()
    }

    /// Open the Archived list, its search box focused, and check what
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
            focus: super::ModalFocus::new(cx),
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

    /// Ask git, off the UI thread, why each archived task or plain worktree
    /// can't be restored;
    /// the open list shows the answers. Reads only: the copies it checks are
    /// never saved.
    pub(crate) fn check_restore_blocks(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.archived_tasks.as_mut() else {
            return;
        };
        self.archived_restore_checks += 1;
        let check = self.archived_restore_checks;
        dialog.check = check;
        let tasks: Vec<Task> = self.task_store.archived().cloned().collect();
        let plain: Vec<WorktreeEntry> =
            archived_plain_worktrees(self.manager.registry.entries()).cloned().collect();
        let registry = self.manager.registry.clone();
        let root = self.data_dir.join("worktrees");
        cx.spawn(async move |this, cx| {
            let blocks = cx
                .background_spawn(async move {
                    let manager = Manager::new(registry, GitWorktrees::new(SystemRunner), root);
                    let tasks = tasks.iter().map(|t| {
                        let block = worktrees::restore_block(&manager, t).map(|b| restore_block_text(&b));
                        (t.id.clone(), block)
                    });
                    let plain = plain.iter().map(|e| {
                        let block =
                            worktrees::worktree_restore_block(&manager, e).map(|b| restore_block_text(&b));
                        (e.id.clone(), block)
                    });
                    tasks.chain(plain).collect::<HashMap<_, _>>()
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

    /// The Archived dialog, when it is open.
    pub(crate) fn render_archived_tasks(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.archived_tasks.as_ref()?;
        let query_text = dialog.query.read(cx).text(cx);
        let rows = archived_rows(self.task_store.tasks(), self.manager.registry.entries(), &query_text);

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
                "Nothing archived."
            } else {
                "Nothing archived matches."
            };
            list = list.child(div().py_2().text_sm().text_color(hx.tx2).child(empty));
        }
        for row in rows {
            // A project it needs gone from the sidebar blocks it before git
            // is asked anything.
            let missing = self.restore_missing_project(row.kind, &row.id);
            let checked = dialog.blocks.get(&row.id);
            let reason = missing
                .clone()
                .map(|why| (why, None))
                .or_else(|| checked.cloned().flatten());
            let restoring = self.restoring_task.as_deref() == Some(row.id.as_str());
            let deleting = self.ending.get(&row.id) == Some(&EndKind::Delete);
            let asking = self.end_confirm.as_ref().is_some_and(|c| c.plan.id == row.id);
            let can_restore = missing.is_none()
                && checked.is_some_and(Option::is_none)
                && self.restoring_task.is_none()
                && !self.ending.contains_key(&row.id)
                && !asking;
            let can_delete = !restoring && !self.ending.contains_key(&row.id);
            let restore_id = row.id.clone();
            let delete_id = row.id.clone();
            let kind = row.kind;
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
                                    .id(row_action_id("archived-task-block", &row.id))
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
                            row_action_id("archived-task-restore", &row.id),
                            if restoring { "Restoring…" } else { "Restore" },
                            can_restore,
                            false,
                            Some(dialog.focus.control_focus(row_action_id("archived-task-restore", &row.id), cx)),
                        )
                        .when(can_restore, |d| {
                            d.on_click(cx.listener(move |ws, _, window, cx| match kind {
                                ArchivedKind::Task => ws.restore_task_action(restore_id.clone(), window, cx),
                                ArchivedKind::Worktree => {
                                    ws.restore_worktree_action(restore_id.clone(), window, cx)
                                }
                            }))
                        }),
                    )
                    .child(
                        row_button(
                            hx,
                            row_action_id("archived-task-delete", &row.id),
                            if deleting { "Deleting…" } else { "Delete…" },
                            can_delete,
                            true,
                            Some(dialog.focus.control_focus(row_action_id("archived-task-delete", &row.id), cx)),
                        )
                        .when(can_delete, |d| {
                            d.on_click(cx.listener(move |ws, _, window, cx| {
                                ws.request_end(delete_id.clone(), EndKind::Delete, window, cx)
                            }))
                        }),
                    ),
            );
        }

        let title = "Archived tasks & worktrees";
        let card = dialog
            .focus
            .card(self.dialog_card(hx, title, cx).id("archived-tasks-card"), title)
            .w(px(560.0))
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
                        "Close",
                        super::dialogs::Tone::Neutral,
                    )
                    .flex_none()
                    .px_4()
                    .on_click(cx.listener(|ws, _, window, cx| ws.close_archived_tasks(window, cx))),
                ),
            )
            .child(dialog.focus.end());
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

    #[test]
    fn a_row_action_is_keyed_by_its_row_not_its_place() {
        // The same row keeps its id wherever a filter puts it; two rows never share one.
        assert_eq!(row_action_id("archived-task-restore", "app/spike"), row_action_id("archived-task-restore", "app/spike"));
        assert_ne!(row_action_id("archived-task-restore", "app/spike"), row_action_id("archived-task-restore", "web/x"));
        assert_ne!(row_action_id("archived-task-restore", "app/spike"), row_action_id("archived-task-delete", "app/spike"));
    }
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
        let rows = archived_rows_at(&tasks, &[], "", now, 0);
        assert_eq!(ids(&rows), ["Fresh", "Legacy", "Old", "Ancient"], "live tasks are left out");
        assert_eq!(rows[0].when, "9:00am");
        assert_eq!(rows[1].repos, "Api, web");
        assert_eq!(rows[1].when, "Nov 25, 7:46pm");
        assert_eq!(rows[2].when, "Nov 14 2023, 10:13pm");

        // By name or by project, any case; surrounding spaces ignored.
        assert_eq!(ids(&archived_rows_at(&tasks, &[], "  oLD ", now, 0)), ["Old"]);
        assert_eq!(ids(&archived_rows_at(&tasks, &[], "API", now, 0)), ["Legacy"]);
        assert_eq!(ids(&archived_rows_at(&tasks, &[], "web", now, 0)), ["Fresh", "Legacy"]);
        assert!(archived_rows_at(&tasks, &[], "live", now, 0).is_empty());
        assert!(archived_rows_at(&tasks, &[], "nothing", now, 0).is_empty());
    }

    fn entry(id: &str, name: &str, created: &str, archived: bool, task_id: Option<&str>) -> WorktreeEntry {
        let (repo, slug) = id.split_once('/').unwrap();
        WorktreeEntry {
            id: id.into(),
            repo: repo.into(),
            repo_root: PathBuf::from(format!("/r/{repo}")),
            branch: format!("feat/{slug}"),
            avatar: worktrees::Avatar::from_slug(slug),
            name: name.into(),
            task_slug: slug.into(),
            path: PathBuf::from(format!("/wt/{id}")),
            session_file: None,
            pr_number: None,
            created_at: created.into(),
            archived,
            agent_kind: AgentKind::default(),
            task_id: task_id.map(Into::into),
            archived_at: None,
        }
    }

    /// Archived plain worktrees are listed with the tasks (one archived
    /// before its archive time was stamped by its creation), and found by
    /// name or project. Live ones and a task's members are not rows.
    #[test]
    fn archived_plain_worktrees_are_listed_with_the_tasks() {
        let now = 1_764_151_200;
        let tasks = vec![
            task("Old", &["app"], "1764140000", Some("1700000000")),
            task("Fresh", &["web"], "900", Some("1764147600")),
        ];
        let entries = vec![
            entry("app/spike", "Login spike", "1764000000", true, None),
            entry("api/live", "Live", "1764150000", false, None),
            entry("app/old-app-feat-old", "Old", "1764140000", true, Some("Old")),
        ];
        let rows = archived_rows_at(&tasks, &entries, "", now, 0);
        assert_eq!(ids(&rows), ["Fresh", "app/spike", "Old"]);
        let spike = &rows[1];
        assert_eq!(spike.kind, ArchivedKind::Worktree);
        assert_eq!(spike.name, "Login spike");
        assert_eq!(spike.repos, "app");
        assert_eq!(rows[0].kind, ArchivedKind::Task);
        assert_eq!(ids(&archived_rows_at(&tasks, &entries, "LOGIN", now, 0)), ["app/spike"]);
        assert_eq!(ids(&archived_rows_at(&tasks, &entries, "app", now, 0)), ["app/spike", "Old"]);
        assert_eq!(archived_plain_worktrees(&entries).count(), 1);
    }
    /// A plain worktree stamped when it was archived sorts by that, as a
    /// task does; one from before the stamp by its creation.
    #[test]
    fn a_plain_worktree_sorts_by_when_it_was_archived() {
        let now = 1_764_151_200;
        let tasks = vec![task("Mid", &["web"], "900", Some("1764100000"))];
        let mut stamped = entry("app/new", "New", "1700000000", true, None);
        stamped.archived_at = Some("1764147600".into());
        let legacy = entry("app/legacy", "Legacy", "1764000000", true, None);
        let rows = archived_rows_at(&tasks, &[legacy, stamped], "", now, 0);
        assert_eq!(ids(&rows), ["app/new", "Mid", "app/legacy"]);
        assert_eq!(rows[0].when, "9:00am");
    }

    /// Restore is refused, saying why, while a project it needs is no
    /// longer in the sidebar (it would come back under nothing).
    #[test]
    fn restore_is_blocked_while_its_project_is_not_listed() {
        let listed = vec![PathBuf::from("/r/app")];
        let app = ("app", Path::new("/r/app"));
        let web = ("web", Path::new("/r/web"));
        assert_eq!(missing_project([app], &listed), None);
        assert_eq!(
            missing_project([app, web], &listed),
            Some("Its project web isn't in the sidebar".to_string())
        );
        assert_eq!(
            missing_project([web], &[]),
            Some("Its project web isn't in the sidebar".to_string())
        );
    }
    /// Only a plain worktree's Restore waits for its project: a task's rows
    /// are under TASKS, listed or not.
    #[test]
    fn a_tasks_restore_is_not_blocked_by_a_missing_project() {
        let gone = [("web", Path::new("/r/web"))];
        assert_eq!(restore_blocked_by_project(ArchivedKind::Task, gone, &[]), None);
        assert_eq!(
            restore_blocked_by_project(ArchivedKind::Worktree, gone, &[]),
            Some("Its project web isn't in the sidebar".to_string())
        );
    }
}
