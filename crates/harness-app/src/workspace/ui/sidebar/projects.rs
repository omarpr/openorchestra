//! The PROJECTS section: each repo's group, its main checkout and worktree
//! rows. Archived projects are listed in their own dialog (`archived_projects`).

use super::*;
use crate::workspace::plain_scope::row_scope;
use crate::workspace::remote::worktree_pane_key;
use crate::workspace::ui::merge_dialog::plain_row_merge_target;
use crate::workspace::sidebar_sort::{SidebarSort, sorted_by_name};
use crate::workspace::task_groups::group_tasks;

/// What a project-menu item does when picked.
type MenuAction = dyn Fn(&mut HarnessWorkspace, &mut Window, &mut Context<HarnessWorkspace>);

/// Width of a row in a reorder panel (panel 240 − 2 × 6 padding),
/// shared with the drag ghost so the ghost is the row's exact size.
const REORDER_ROW_W: f32 = 228.0;

fn project_card() -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(gpui::rems(3.5))
        .px_2()
        .py_1p5()
        .rounded_md()
}

// Reserve both lines even for a clean checkout and keep the status pill out of row sizing.
fn project_card_title() -> gpui::Div {
    div().flex().items_center().gap_2().h(gpui::rems(1.4))
}

fn project_card_details() -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        // Air between the status pill above and the badges, on every row
        // (the title box gave up 0.1rem so the card height is unchanged).
        .mt(px(4.0))
        .h(gpui::rems(1.1))
        .overflow_hidden()
}

/// A reorder row's inside: the name, then the four-dot grip on the right.
fn reorder_row_content(hx: &HarnessTheme, name: &str, grip: gpui::Div) -> gpui::Div {
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_sm()
                .text_color(hx.tx0)
                .child(name.to_string()),
        )
        .child(
            div()
                .size(px(22.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(grip),
        )
}

/// The row that follows the cursor while dragging in a reorder panel: the
/// same row, lifted (raised surface, accent border, shadow).
struct ReorderRowGhost {
    name: String,
    hx: HarnessTheme,
}

impl Render for ReorderRowGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let hx = &self.hx;
        let dot = || div().size(px(3.0)).rounded_full().bg(hx.tx1);
        let grip = div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(div().flex().gap(px(3.0)).child(dot()).child(dot()))
            .child(div().flex().gap(px(3.0)).child(dot()).child(dot()));
        div()
            .w(px(REORDER_ROW_W))
            .flex()
            .items_center()
            .pl_2()
            .pr_1()
            .py_1()
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.accent)
            .shadow_lg()
            .cursor(gpui::CursorStyle::ClosedHand)
            .child(reorder_row_content(hx, &self.name, grip))
    }
}

/// A row of a reorder panel: a grouped Tasks list's project label, or a
/// row to move (its key, its label and, grouped, its group).
enum ReorderPanelRow {
    Label(String),
    Item {
        key: String,
        label: String,
        group: Option<GroupKey>,
    },
}

/// The worktrees PROJECTS lists under a project, and how many it leaves to
/// TASKS: a worktree `in_task` says is a task's belongs to the task and is
/// listed only there, TASKS collapsed or not.
fn project_rows<T>(worktrees: &[T], in_task: impl Fn(&T) -> bool) -> (Vec<&T>, usize) {
    let (in_tasks, rows): (Vec<&T>, Vec<&T>) = worktrees.iter().partition(|wt| in_task(wt));
    (rows, in_tasks.len())
}

/// The line that stands in, under a project, for its `n` task worktrees.
fn in_tasks_label(n: usize) -> String {
    format!("{n} in tasks")
}

impl HarnessWorkspace {
    pub(crate) fn render_repo_group(
        &self,
        hx: &HarnessTheme,
        repo: &crate::data::RepoView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.prefs.collapsed.contains(&repo.name);
        let repo_name = repo.name.clone();
        let count = repo.worktrees.len();
        // Collapsed, its rows' agents are out of sight: the same chip a
        // folded Tasks card shows says how many need you or are working.
        // Counted on every render, as the rail's Projects badge is.
        let activity = collapsed
            .then(|| {
                let (working, needs_you) = self.project_activity_of(repo);
                crate::workspace::ui::rail::fold_badge_chip(hx, working, needs_you)
            })
            .flatten();

        // A small icon button in the repo header, styled like the section `+`
        // controls. Shown only while the header is hovered (or its menu is
        // open): on every project at once they were clutter, and they are
        // second-nature targets for the row you're already pointing at.
        let header_group = repo_element_id("repo-header", &repo.name);
        let menu_open = self
            .project_menu
            .as_ref()
            .is_some_and(|(r, _, _)| r == &repo.name);
        let header_icon = |id_prefix: &'static str, glyph: AnyElement, tip_text: &'static str| {
            div()
                .id(repo_element_id(id_prefix, &repo.name))
                .when(!menu_open, |d| {
                    d.opacity(0.0)
                        .group_hover(header_group.clone(), |s| s.opacity(1.0))
                })
                .size(px(20.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_md()
                .text_xs()
                .text_color(hx.tx2)
                .cursor_pointer()
                .tooltip(tip(tip_text))
                .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
                .child(glyph)
        };
        let text = |glyph: &'static str| div().child(glyph).into_any_element();

        let header = div()
            .group(header_group.clone())
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .child(
                div()
                    .id(repo_element_id(ID_TOGGLE, &repo.name))
                    .flex()
                    .flex_1()
                    // Shrinkable, with the name ellipsing below: four header
                    // icons no longer fit beside a long project name, and
                    // without this the row overflowed and pushed the trash
                    // button past the sidebar's edge.
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        // Persisted, so a collapsed project stays collapsed
                        // across restarts. `remove` on expand keeps the prefs
                        // file to just the collapsed ones (see Prefs::collapsed).
                        if !ws.prefs.collapsed.remove(&repo_name) {
                            ws.prefs.collapsed.insert(repo_name.clone());
                        }
                        ws.save_prefs(cx);
                        cx.notify();
                    }))
                    .child(div().text_xs().text_color(hx.tx2).child(if collapsed {
                        "▸"
                    } else {
                        "▾"
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .child(repo.name.clone()),
                    )
                    .when(count > 0, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child(format!(
                                    "{count} {}",
                                    if count == 1 { "worktree" } else { "worktrees" }
                                )),
                        )
                    })
                    .children(activity),
            )
            // New worktree, then the ⋯ menu (setup scripts, archive, remove).
            //
            // `+` is the classic per-project entry point: it opens the new-task
            // dialog as a "New worktree" form (name and branch) for this one
            // project, which makes a plain worktree with no task — listed
            // here, under its project, not under TASKS.
            .child(
                header_icon(ID_NEW_WT, text("+"), "New worktree in this project").on_click({
                    let new_wt_repo = repo.name.clone();
                    cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.open_new_task_for_repo(&new_wt_repo, window, cx);
                    })
                }),
            )
            // Everything else lives in one labeled menu (also on right-click),
            // so "remove" is a word in a list rather than an × that sat one
            // icon away from archive.
            .child(
                header_icon(ID_MORE, text("⋯"), "More actions").on_mouse_down(MouseButton::Left, {
                    let menu_repo = repo.name.clone();
                    cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        ws.project_menu = Some((
                            menu_repo.clone(),
                            ev.position.x - px(150.0),
                            ev.position.y + px(8.0),
                        ));
                        cx.notify();
                    })
                }),
            );
        let header = div()
            .on_mouse_down(MouseButton::Right, {
                let menu_repo = repo.name.clone();
                cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    ws.project_menu = Some((menu_repo.clone(), ev.position.x, ev.position.y));
                    cx.notify();
                })
            })
            .child(header);

        let mut group = div().flex().flex_col().child(header);

        if !collapsed {
            let mut body = div()
                .flex()
                .flex_col()
                .ml(px(15.0))
                .pl_1()
                .border_l_1()
                .border_color(hx.border);
            // Main checkout first, then the project's worktrees that no task
            // owns. A task's worktree is listed under TASKS only, with a quiet
            // "N in tasks" line here in its place.
            body = body.child(self.render_main_entry(hx, repo, cx));
            let (rows, in_tasks) = project_rows(&repo.worktrees, |wt| wt.task_id.is_some());
            for wt in rows {
                body = body.child(self.render_project_worktree_row(hx, &repo.repo_root, wt, cx));
            }
            if in_tasks > 0 {
                body = body.child(
                    div()
                        .id(repo_element_id("in-tasks", &repo.name))
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(in_tasks_label(in_tasks))
                        .tooltip(tip("Listed under TASKS")),
                );
            }
            group = group.child(body);
        }
        group
    }

    /// One worktree under its project in PROJECTS: name, badges and agent
    /// pill. Clicking it selects the owning task focused on this member,
    /// i.e. exactly what clicking the same row under TASKS does.
    pub(crate) fn render_project_worktree_row(
        &self,
        hx: &HarnessTheme,
        repo_root: &Path,
        wt: &crate::data::WorktreeView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sel = match &wt.task_id {
            Some(t) => Selection::Task {
                task_id: t.clone(),
                member_id: Some(wt.id.clone()),
            },
            None => Selection::Worktree(wt.id.clone()),
        };
        let status = self.branch_status(repo_root, &wt.branch);
        let pr = status.and_then(|status| status.pr.as_ref());
        // Match on where the selection actually lands, not its exact shape: a
        // task selected from TASKS, a restore, or the conductor can carry
        // `member_id: None` (the home member) or a bare `Worktree` id, and an
        // exact `==` against this row's own selection missed those.
        // Only a worktree no task owns gets a row here (see `project_rows`).
        let selected = !self.center_covered()
            && self.resolve().is_some_and(|r| r.path == wt.path);
        // The live status pass keeps the counts current: a task member's on
        // the member, a plain worktree's on its own row.
        let member = self
            .data
            .tasks
            .iter()
            .flat_map(|t| t.members.iter())
            .find(|m| m.worktree_id == wt.id);
        // What the PR watcher, Merge and `oo` know this row by: its task, or
        // for a plain worktree its own scope.
        let scope = row_scope(wt.task_id.as_deref(), &wt.id);
        let look = self.agent_look(&wt.path);
        let agent = tile_state(
            self.agent_status.get(&wt.path).copied().unwrap_or(AgentState::Unknown),
            look,
        );
        let ending = self.ending_for(wt.task_id.as_deref(), &wt.id);
        // Rename acts on the owning task (that is what the menu keys on), so
        // the field opens here as well as on the TASKS card — before, a rename
        // started from this row put its input in TASKS, collapsed or not, and
        // looked like nothing happened.
        let rename_key = wt.task_id.as_deref().unwrap_or(&wt.id);
        let renaming = matches!(self.edit_kind(), Some(EditKind::Rename(rid)) if rid == rename_key);
        let name_el: AnyElement = match renaming.then(|| self.edit_editor()).flatten() {
            // Clicks in the field stay in the field: the row's own click would
            // re-select it and pull focus back to the terminal.
            Some(editor) => div()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                )
                .child(self.render_input(hx, editor, cx))
                .into_any_element(),
            None => div()
                .text_sm()
                .line_height(gpui::rems(1.15))
                .text_color(hx.tx0)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(wt.name.clone())
                .into_any_element(),
        };
        let counts = match member {
            Some(m) => git_counts(hx, m.ahead, m.behind, m.dirty),
            None => git_counts(hx, wt.ahead, wt.behind, wt.dirty),
        };
        let subtitle = project_card_details()
            .children(pr.map(|pr| pr_badge(hx, pr)))
            // What is new on the PR, and helper requests waiting here, as a
            // task member's row shows them.
            .children(self.pr_news_chip(hx, &scope, &wt.id, cx))
            .children(self.spawn_request_chip(hx, &scope, &wt.id, cx))
            .children(counts.map(|chip| chip.flex_shrink(1.0).min_w_0().overflow_hidden()))
            .children(status.and_then(|status| ci_badge(hx, status, self.anim_secs())));
        project_card()
            .id(gpui::SharedString::from(format!("project-wt-{}", wt.id)))
            .mx_1()
            .my_0p5()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            // Going away: dimmed and inert until it's gone.
            .when(ending.is_some(), |d| d.opacity(0.55))
            .when(ending.is_none(), |d| {
                let hover_bg = row_hover_bg(hx, selected);
                d.cursor_pointer().hover(move |d| d.bg(hover_bg)).on_click(
                    cx.listener(move |ws, _, window, cx| ws.select(sel.clone(), window, cx)),
                )
            })
            // The same Rename / Archive / Delete menu the TASKS card has —
            // keyed on the owning task, since that is what those act on.
            .on_mouse_down(MouseButton::Right, {
                let menu_id = wt.task_id.clone().unwrap_or_else(|| wt.id.clone());
                let merge = match &wt.task_id {
                    // A task's member merges from its task's row.
                    Some(_) => None,
                    None => plain_row_merge_target(None, &wt.id, pr),
                };
                let pr = pr_menu_target(pr);
                cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    ws.menu = Some(CardMenu {
                        id: Some(menu_id.clone()),
                        pr: pr.clone(),
                        merge: merge.clone(),
                        x: ev.position.x,
                        y: ev.position.y,
                    });
                    cx.notify();
                })
            })
            // Keep the full name and branch available on hover.
            .tooltip(tip(format!(
                "{} · {}. Right-click to rename, archive or delete",
                wt.name, wt.branch
            )))
            // Grey while it's being archived or deleted: the busy pill says
            // so, and a state colour there would be about an agent going away.
            .child(state_tile(
                hx,
                ICON_WORKTREE,
                if ending.is_some() {
                    AgentState::Unknown
                } else {
                    agent
                },
                self.anim_secs(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        project_card_title()
                            .child(div().flex_1().min_w_0().child(name_el))
                            .children(self.remote_dot(
                                hx,
                                format!("remote-dot-wt-{}", wt.id),
                                &worktree_pane_key(wt.task_id.as_deref(), &wt.id),
                            ))
                            .child(match ending {
                                Some(kind) => busy_pill(hx, kind.doing_label(), self.anim_secs())
                                    .into_any_element(),
                                None => agent_pill(hx, look, self.anim_secs()).into_any_element(),
                            }),
                    )
                    .child(subtitle),
            )
    }

    pub(crate) fn render_main_entry(
        &self,
        hx: &HarnessTheme,
        repo: &crate::data::RepoView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected =
            self.selection == Selection::Main(repo.name.clone()) && !self.center_covered();
        let repo_name = repo.name.clone();

        // Live agent state on the main checkout — main is first-class (D8
        // revised), so an agent run on it shows the same pill a worktree does,
        // keyed on the repo root the status watcher now watches.
        let look = self.agent_look(&repo.repo_root);
        let agent = tile_state(
            self.agent_status.get(&repo.repo_root).copied().unwrap_or(AgentState::Unknown),
            look,
        );

        let title = if repo.head_branch.is_empty() {
            "Checkout"
        } else {
            &repo.head_branch
        };
        let status = self.branch_status(&repo.repo_root, &repo.head_branch);
        let pr = status.and_then(|status| status.pr.as_ref());
        let ci = status.and_then(|status| ci_badge(hx, status, self.anim_secs()));
        let counts = git_counts(hx, repo.ahead, repo.behind, repo.dirty)
            .map(|chip| chip.flex_shrink(1.0).min_w_0().overflow_hidden());
        let subtitle = project_card_details()
            .children(pr.map(|pr| pr_badge(hx, pr)))
            .children(counts)
            .children(ci);

        project_card()
            .id(repo_element_id(ID_MAIN, &repo.name))
            .mx_1()
            .my_0p5()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            .cursor_pointer()
            .hover({
                let hover_bg = row_hover_bg(hx, selected);
                move |d| d.bg(hover_bg)
            })
            .tooltip(tip(format!("{} · {title}", repo.name)))
            .on_click(cx.listener(move |ws, _, window, cx| {
                ws.select(Selection::Main(repo_name.clone()), window, cx);
            }))
            .when_some(pr_menu_target(pr), |d, pr| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        ws.menu = Some(CardMenu {
                            id: None,
                            pr: Some(pr.clone()),
                            merge: None,
                            x: ev.position.x,
                            y: ev.position.y,
                        });
                        cx.notify();
                    }),
                )
            })
            .child(state_tile(hx, ICON_MAIN_CHECKOUT, agent, self.anim_secs()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        project_card_title()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .line_height(gpui::rems(1.15))
                                    .text_color(hx.tx0)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(title.to_string()),
                            )
                            .children(self.remote_dot(
                                hx,
                                format!("remote-dot-main-{}", repo.name),
                                &format!("main:{}", repo.name),
                            ))
                            .child(agent_pill(hx, look, self.anim_secs())),
                    )
                    .child(subtitle),
            )
    }

    /// The "Reorder projects" / "Reorder tasks" panel: the list's sort
    /// choice (Manual, Name A→Z, Name Z→A), then every row with a four-dot
    /// grip on the right; drag a whole row onto another row to move it
    /// there. Sorted by name, the rows are shown in that order and can't be
    /// dragged; the saved manual order is kept for when Manual is chosen.
    pub(crate) fn render_reorder_panel(
        &self,
        hx: &HarnessTheme,
        list_kind: ReorderList,
        x: Pixels,
        y: Pixels,
        list_max_h: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Four dots in a 2×2 grid — the drag handle.
        let grip = |color: gpui::Rgba| {
            let dot = || div().size(px(3.0)).rounded_full().bg(color);
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(div().flex().gap(px(3.0)).child(dot()).child(dot()))
                .child(div().flex().gap(px(3.0)).child(dot()).child(dot()))
        };
        let sort = match list_kind {
            ReorderList::Projects => self.prefs.projects_sort,
            ReorderList::Tasks => self.prefs.tasks_sort,
        };
        let manual = sort == SidebarSort::Manual;
        let grouped = list_kind == ReorderList::Tasks && self.prefs.tasks_grouped;
        // In the order the sidebar shows: label rows naming a grouped Tasks
        // list's projects, and the rows to move.
        let rows: Vec<ReorderPanelRow> = match list_kind {
            ReorderList::Projects => self
                .repos_shown()
                .into_iter()
                .map(|r| ReorderPanelRow::Item {
                    key: r.name.clone(),
                    label: r.name.clone(),
                    group: None,
                })
                .collect(),
            ReorderList::Tasks if grouped => {
                let repo_order: Vec<&str> =
                    self.repos_shown().into_iter().map(|r| r.name.as_str()).collect();
                let mut rows = Vec::new();
                for group in group_tasks(&self.data.tasks, &repo_order, sort) {
                    if let GroupKey::Project(name) = &group.key {
                        rows.push(ReorderPanelRow::Label(name.to_uppercase()));
                    }
                    rows.extend(group.tasks.iter().map(|t| ReorderPanelRow::Item {
                        key: t.id.clone(),
                        label: t.name.clone(),
                        group: Some(group.key.clone()),
                    }));
                }
                rows
            }
            ReorderList::Tasks => sorted_by_name(&self.data.tasks, sort, |t| &t.name)
                .into_iter()
                .map(|t| ReorderPanelRow::Item {
                    key: t.id.clone(),
                    label: t.name.clone(),
                    group: None,
                })
                .collect(),
        };
        let mut choices = div()
            .mx_1()
            .p(px(2.0))
            .flex()
            .gap(px(2.0))
            .rounded_md()
            .bg(hx.surface);
        for choice in SidebarSort::ALL {
            let on = choice == sort;
            choices = choices.child(
                div()
                    .id(gpui::SharedString::from(format!("reorder-sort-{}", choice.label())))
                    .flex_1()
                    .px_1()
                    .py(px(3.0))
                    .rounded_md()
                    .text_xs()
                    .text_center()
                    .whitespace_nowrap()
                    .text_color(if on { hx.tx0 } else { hx.tx2 })
                    .when(on, |d| d.bg(hx.surface2))
                    .cursor_pointer()
                    .hover(|d| d.text_color(hx.tx0))
                    .child(choice.label())
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        let field = match list_kind {
                            ReorderList::Projects => &mut ws.prefs.projects_sort,
                            ReorderList::Tasks => &mut ws.prefs.tasks_sort,
                        };
                        if *field != choice {
                            *field = choice;
                            ws.save_prefs(cx);
                        }
                        cx.notify();
                    })),
            );
        }
        let title = match list_kind {
            ReorderList::Projects => "REORDER PROJECTS",
            ReorderList::Tasks => "REORDER TASKS",
        };
        let mut list = div()
            .id("reorder-list")
            .flex()
            .flex_col()
            .gap_0p5()
            .min_h_0()
            .max_h(list_max_h)
            .overflow_y_scroll();
        for (i, row) in rows.into_iter().enumerate() {
            let (key, label, group) = match row {
                ReorderPanelRow::Label(text) => {
                    list = list.child(
                        div()
                            .id(("reorder-row", i))
                            .px_2()
                            .pt_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx2)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(text),
                    );
                    continue;
                }
                ReorderPanelRow::Item { key, label, group } => (key, label, group),
            };
            if !manual {
                // Sorted by name: the row only, nothing to drag.
                list = list.child(
                    div()
                        .id(("reorder-row", i))
                        .flex()
                        .items_center()
                        .pl_2()
                        .pr_1()
                        .py_1()
                        .rounded_md()
                        .child(reorder_row_content(hx, &label, div())),
                );
                continue;
            }
            let drop_key = key.clone();
            let drop_group = group.clone();
            let over_group = group.clone();
            let ghost_label = label.clone();
            let ghost_theme = hx.clone();
            let drop_bg = tint(hx.accent, 0.16);
            list = list.child(
                div()
                    .id(("reorder-row", i))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_2()
                    .pr_1()
                    .py_1()
                    .rounded_md()
                    // The whole row is the drag handle; the grip just says so.
                    .cursor(gpui::CursorStyle::OpenHand)
                    .hover(|d| d.bg(hx.surface))
                    .tooltip(tip("Drag to reorder"))
                    // What follows the cursor is the row itself, at its own
                    // width, so it reads as moving the row — not a label.
                    .on_drag(
                        DraggedReorderRow {
                            list: list_kind,
                            key,
                            group,
                        },
                        move |_, _, _, cx| {
                            let name = ghost_label.clone();
                            let hx = ghost_theme.clone();
                            cx.new(|_| ReorderRowGhost { name, hx })
                        },
                    )
                    // The row under the cursor while dragging is where the
                    // dragged row will land (same list, and same group
                    // in the grouped Tasks list, only).
                    .drag_over::<DraggedReorderRow>(move |d, dragged, _, _| {
                        if dragged.list == list_kind && dragged.group == over_group {
                            d.bg(drop_bg)
                        } else {
                            d
                        }
                    })
                    .on_drop(
                        cx.listener(move |ws, dragged: &DraggedReorderRow, window, cx| {
                            // Across groups a move would have to change a
                            // task's project, which it cannot.
                            if dragged.list != list_kind || dragged.group != drop_group {
                                return;
                            }
                            match list_kind {
                                ReorderList::Projects => {
                                    ws.move_repo(&dragged.key, &drop_key, window, cx)
                                }
                                ReorderList::Tasks => {
                                    ws.move_task(&dragged.key, &drop_key, window, cx)
                                }
                            }
                        }),
                    )
                    .child(reorder_row_content(hx, &label, grip(hx.tx2))),
            );
        }
        div()
            .absolute()
            .left(x)
            .top(y)
            .w(px(REORDER_PANEL_W))
            .p(px(6.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child(title),
            )
            .child(choices)
            .when(list_kind == ReorderList::Tasks, |d| {
                d.child(
                    div()
                        .id("reorder-group-by-project")
                        .role(gpui::Role::Switch)
                        .aria_label("Group by project")
                        .aria_toggled(if grouped { gpui::Toggled::True } else { gpui::Toggled::False })
                        .mx_1()
                        .px_1()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|d| d.bg(hx.surface))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(hx.tx0)
                                .child("Group by project"),
                        )
                        .child(crate::workspace::ui::settings::switch(grouped, hx))
                        .on_click(cx.listener(|ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.prefs.tasks_grouped = !ws.prefs.tasks_grouped;
                            ws.save_prefs(cx);
                            cx.notify();
                        })),
                )
            })
            .when(!manual, |d| {
                d.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child("Sorted by name. Choose Manual to drag."),
                )
            })
            .child(list)
            .child(
                div()
                    .id("reorder-done")
                    .mt_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .text_center()
                    .text_color(hx.tx0)
                    .bg(hx.surface)
                    .cursor_pointer()
                    .hover(|d| d.bg(hx.surface_hover))
                    .child("Done")
                    .on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.reorder_panel = None;
                        cx.notify();
                    })),
            )
    }

    /// The project header's ⋯ / right-click menu.
    pub(crate) fn render_project_menu(
        &self,
        hx: &HarnessTheme,
        repo: &str,
        x: Pixels,
        y: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = |label: &'static str, danger: bool, run: Box<MenuAction>| {
            self.menu_item(
                hx,
                label,
                danger,
                cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.project_menu = None;
                    run(ws, window, cx);
                }),
            )
        };
        let (r1, r2, r3, r4) = (
            repo.to_string(),
            repo.to_string(),
            repo.to_string(),
            repo.to_string(),
        );
        let (up, down) = (
            self.repo_can_shift(repo, true),
            self.repo_can_shift(repo, false),
        );
        let (r5, r6) = (repo.to_string(), repo.to_string());
        div()
            .absolute()
            .left(x)
            .top(y)
            .w(px(190.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .child(item(
                "New worktree…",
                false,
                Box::new(move |ws, w, cx| ws.open_new_task_for_repo(&r1, w, cx)),
            ))
            .child(item(
                "Edit setup scripts…",
                false,
                Box::new(move |ws, w, cx| {
                    ws.open_project_hooks(&r2, HookScriptPhase::Setup, w, cx)
                }),
            ))
            .when(up, |d| {
                d.child(item(
                    "Move up",
                    false,
                    Box::new(move |ws, w, cx| ws.shift_repo(&r5, true, w, cx)),
                ))
            })
            .when(down, |d| {
                d.child(item(
                    "Move down",
                    false,
                    Box::new(move |ws, w, cx| ws.shift_repo(&r6, false, w, cx)),
                ))
            })
            .child(div().h(px(1.0)).mx_1().bg(hx.border))
            .child(item(
                "Archive project",
                false,
                Box::new(move |ws, w, cx| ws.archive_repo(r3.clone(), w, cx)),
            ))
            .child(item(
                "Remove project…",
                true,
                Box::new(move |ws, _, cx| ws.request_removal(Removal::Project(r4.clone()), cx)),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{in_tasks_label, project_rows};

    #[test]
    fn task_worktrees_are_listed_under_tasks_only() {
        // (name, owned by a task)
        let wts = [("loose", false), ("t1", true), ("t2", true)];
        let (rows, in_tasks) = project_rows(&wts, |w| w.1);
        assert_eq!(rows.iter().map(|w| w.0).collect::<Vec<_>>(), ["loose"]);
        assert_eq!(in_tasks, 2);
    }

    #[test]
    fn the_stand_in_line_counts_task_worktrees() {
        assert_eq!(in_tasks_label(1), "1 in tasks");
        assert_eq!(in_tasks_label(3), "3 in tasks");
    }
}
