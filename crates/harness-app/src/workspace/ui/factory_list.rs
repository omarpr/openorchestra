//! The Factory view's run list: every factory run, grouped under
//! `Needs you (n)`-style headers, one row each with a state dot, the task,
//! its one line, its time and its action; an idea's items in rows of their
//! own under it, and queued runs with their place in line.

use ::factory::{Run, RunState};

use super::super::*;
use super::factory_view::{FactoryView, RETRY_TIP, RunPane, RunPaneKey, fv_button, now_secs, start_run_blocked};
use crate::workspace::factory::triage_answer;
use crate::workspace::factory_board::{
    BoardEntry, CurrentTone, Group, ListRow, RowAction, RowMarkDone, StageMark, chip_marks, display_stamp,
    elapsed_text, group_header, group_of, grouped, idea_line, item_line, local_offset_secs, why_several,
    idea_items, morning_summary, pr_number, pr_url, progress_label, queue_places, queued_text, risk_high_range,
    workflow_display_name,
    held_retry_offered, row_group, row_line, summary_line, summary_parts, summary_runs, with_verify_words,
};

/// A row's state dot.
const DOT: f32 = 8.0;
/// The gap between the dot and the text beside it.
const DOT_GAP: f32 = 8.0;
/// The most a row's repo name takes before it is cut short.
const REPO_MAX_W: f32 = 110.0;

/// The badge on run `run`'s row: "Skill to approve" while its
/// verification skill is asked for up front (`early`); none once verify is
/// held for it, which its Needs you group already says.
pub(super) fn skill_badge(run: &Run, early: bool) -> Option<&'static str> {
    (early && !crate::workspace::factory::held_for_skill(run)).then_some("Skill to approve")
}

/// The colour of `group`: its row's dot and the run header's state pill.
pub(super) fn group_color(group: Group, hx: &HarnessTheme) -> Rgba {
    match group {
        Group::NeedsYou => hx.amber,
        Group::Running => hx.accent,
        Group::Limited | Group::Queued => hx.tx2,
        Group::Failed => hx.red,
        Group::Done => hx.green,
    }
}

/// The run header's state pill.
pub(super) fn group_label(group: Group) -> &'static str {
    match group {
        Group::NeedsYou => "Needs you",
        Group::Running => "Running",
        Group::Limited => "Waiting on limit",
        Group::Queued => "Queued",
        Group::Failed => "Failed",
        Group::Done => "Done",
    }
}

/// The colour of a row's line in `group`.
fn line_color(group: Group, hx: &HarnessTheme) -> Rgba {
    match group {
        Group::NeedsYou => hx.amber,
        Group::Running => hx.accent,
        Group::Limited | Group::Queued | Group::Done => hx.tx2,
        Group::Failed => hx.red,
    }
}

/// A row's time: how long the run has been going (`7h 12m total`) while it
/// is active, else when its last attempt finished (when it started, if that
/// attempt has not).
fn row_time(run: &Run, now_secs: u64, offset_secs: i32) -> String {
    if run.is_active() {
        return run
            .created_at
            .trim()
            .parse::<u64>()
            .map(|s| format!("{} total", elapsed_text(now_secs.saturating_sub(s))))
            .unwrap_or_default();
    }
    let stamp = run
        .attempts
        .last()
        .and_then(|a| a.finished_at.as_deref())
        .unwrap_or(&run.created_at);
    display_stamp(stamp, now_secs, offset_secs)
}

/// A list row's one line: [`row_line`], but a running run's shows its
/// progress (`implement · 4 of 5`), or its stage alone when the workflow
/// is not known, since the row's time is beside it; a queued run's, its
/// `place` in line.
fn list_row_line(
    bp: Option<&::factory::Blueprint>,
    run: &Run,
    now_secs: u64,
    place: Option<usize>,
) -> String {
    match &run.state {
        RunState::Running { stage } => bp
            .map(|bp| progress_label(bp, run))
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| stage.clone()),
        RunState::Queued { .. } => queued_text(place),
        _ => row_line(bp, run, now_secs),
    }
}

/// The held actions' tooltip while a Mark ready of the run is running.
const MARKING_READY_TIP: &str = "Marking the PR ready…";

/// A row's line with its `risk high` word, if it has one, in the warning
/// colour ([`risk_high_range`]); the rest takes the row's colour.
fn warned_text(text: String, hx: &HarnessTheme) -> gpui::StyledText {
    let style = gpui::HighlightStyle {
        color: Some(hx.amber.into()),
        ..Default::default()
    };
    let range = risk_high_range(&text);
    gpui::StyledText::new(text).with_highlights(range.map(|r| (r, style)))
}

/// A task Factory tab's run picker row's width.
const PICKER_ROW_W: f32 = 220.0;

/// What a task Factory tab's run picker calls a run: an idea's item by its
/// number, an idea split into items `Idea`, any other run by its workflow.
fn picker_label(run: &Run, idea: bool) -> String {
    match run.item {
        Some(k) => format!("Item {k}"),
        None if idea => "Idea".to_string(),
        None => workflow_display_name(&run.blueprint).to_string(),
    }
}

impl HarnessWorkspace {
    /// A task Factory tab's run picker, over its run while the task has
    /// more than one: `runs` (newest first) side by side, each drawn as the
    /// Factory page's run list draws a row (its state dot, its name and
    /// time, its one line under them), the one `pane` shows selected.
    /// Clicking one shows it in the tab (`key`).
    pub(super) fn render_task_run_picker(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        runs: &[&BoardEntry],
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (now, offset) = (now_secs(), local_offset_secs());
        let places = queue_places(&self.factory_board);
        let rows = runs.iter().map(|e| {
            let run_id = e.run.id.clone();
            let selected = pane.chosen.as_deref() == Some(run_id.as_str());
            let group = group_of(&e.run);
            let bp = self.factory_entry_blueprint(e);
            let idea = !idea_items(&self.factory_board, e).is_empty();
            let line = with_verify_words(
                &e.run,
                list_row_line(bp, &e.run, now, places.get(&run_id).copied()),
                &e.verify_words,
            );
            let hover = if selected {
                row_hover_bg(hx, true)
            } else {
                hx.surface_hover
            };
            let choose_key = key.clone();
            let choose_id = run_id.clone();
            let label = picker_label(&e.run, idea);
            div()
                .id(gpui::SharedString::from(format!("task-run-{run_id}")))
                .role(gpui::Role::Button)
                .aria_label(format!("{label}: {line}"))
                .flex()
                .flex_col()
                .flex_none()
                .w(px(PICKER_ROW_W))
                .gap_0p5()
                .pl(px(6.0))
                .pr_2()
                .py(px(6.0))
                .rounded_md()
                // Every row has the border, so selecting one moves nothing.
                .border_l(px(2.0))
                .border_color(if selected {
                    hx.accent
                } else {
                    gpui::transparent_black().into()
                })
                .cursor_pointer()
                .when(selected, |d| d.bg(selected_row_bg(hx)))
                .hover(move |d| d.bg(hover))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.choose_factory_run(&choose_key, &choose_id, window, cx)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(DOT_GAP))
                        .min_w_0()
                        .child(div().flex_none().size(px(DOT)).rounded_full().bg(group_color(group, hx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .truncate()
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child(row_time(&e.run, now, offset)),
                        ),
                )
                .child(
                    div()
                        .id(gpui::SharedString::from(format!("task-run-line-{run_id}")))
                        .min_w_0()
                        .pl(px(DOT + DOT_GAP))
                        .text_xs()
                        .text_color(line_color(group, hx))
                        .truncate()
                        .tooltip(tip(line.clone()))
                        .child(line),
                )
        });
        div()
            .id("task-run-picker")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .w_full()
            .min_w_0()
            .px_2()
            .py_1p5()
            .bg(hx.bg1)
            .border_b_1()
            .border_color(hx.border)
            .overflow_x_scroll()
            .child(
                div()
                    .flex_none()
                    .px_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child(format!("RUNS ({})", runs.len())),
            )
            .children(rows)
            .into_any_element()
    }
}

impl HarnessWorkspace {
    /// The run list: every run, grouped under `Needs you (n)`-style headers,
    /// an idea's items under it. The Factory view draws it, or the list
    /// panel while it shows Factories.
    pub(crate) fn render_factory_list(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (now, offset) = (now_secs(), local_offset_secs());
        let places = queue_places(&self.factory_board);
        let mut list = div()
            .id("factory-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_1()
            .pb_2();
        for (group, rows) in grouped(&self.factory_board) {
            list = list.child(
                div()
                    .flex_none()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child(group_header(group, rows.len())),
            );
            for row in &rows {
                list = list.child(self.render_factory_row(view, row, &places, now, offset, hx, cx));
                for item in &row.items {
                    let place = places.get(&item.run.id).copied();
                    list = list.child(self.render_factory_item_row(view, item, place, hx, cx));
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(34.0))
                    .px_3()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx1)
                            .child("FACTORY"),
                    )
                    // What the empty view's "Start a factory run" does, once
                    // there are runs.
                    .child({
                        let blocked = start_run_blocked(!self.data.repos.is_empty());
                        fv_button("factory-new-run", "New run", true, blocked.is_none(), hx)
                            .when_some(blocked, |d, why| d.tooltip(tip(why)))
                            .when(blocked.is_none(), |d| {
                                d.on_click(cx.listener(|ws, _, window, cx| {
                                    ws.start_factory_run_from_view(window, cx)
                                }))
                            })
                    }),
            )
            .children(self.render_factory_summary(hx, cx))
            .child(list)
            .into_any_element()
    }

    /// The morning summary under the list's title: what happened since the
    /// view was last open, each count a link to the first run of its group.
    /// Nothing while every count is 0.
    fn render_factory_summary(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let since = self.factory_summary_since();
        let held = |id: &str| self.factory_run_lease(id);
        let summary = morning_summary(summary_runs(&self.factory_board, held), since);
        let (now, offset) = (now_secs(), local_offset_secs());
        let (prefix, parts) = summary_parts(&summary, since, now, offset)?;
        let mut line = div()
            .id("factory-summary")
            .aria_label(summary_line(&summary, since, now, offset).unwrap_or_default())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_1()
            .px_3()
            .pb_1()
            .text_xs()
            .text_color(hx.tx2)
            .child(prefix);
        let groups = grouped(&self.factory_board);
        for (i, (group, text)) in parts.into_iter().enumerate() {
            if i > 0 {
                line = line.child("·");
            }
            // The first run of the group, as the list shows it; a "needs
            // you" count that is all failed runs links to the first of those.
            let first_of = |g: Group| {
                groups
                    .iter()
                    .find(|(found, _)| *found == g)
                    .and_then(|(_, rows)| rows.first().map(|r| r.current.run.id.clone()))
            };
            let first = first_of(group).or_else(|| (group == Group::NeedsYou).then(|| first_of(Group::Failed)).flatten());
            let accent = hx.accent;
            line = line.child(
                div()
                    .id(("factory-summary-count", i))
                    .role(gpui::Role::Button)
                    .aria_label(text.clone())
                    .when(first.is_some(), |d| {
                        d.cursor_pointer().hover(move |d| d.text_color(accent))
                    })
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        if let Some(id) = &first {
                            ws.choose_factory_run(&RunPaneKey::Page, id, window, cx);
                        }
                    }))
                    .child(text),
            );
        }
        Some(line.into_any_element())
    }

    /// The one action button of run `e`'s row, while it has one; it acts
    /// without choosing the row.
    fn factory_row_button(
        &self,
        e: &BoardEntry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let run_id = e.run.id.clone();
        let failed = matches!(e.run.state, RunState::Failed { .. });
        let id = |what: &str| gpui::SharedString::from(format!("factory-row-{what}-{run_id}"));
        let act_id = run_id.clone();
        let button = match self.factory_row_action(e) {
            RowAction::None => None,
            RowAction::Held => {
                return Some(self.render_held_actions(e, "factory-row", hx, cx).into_any_element());
            }
            RowAction::Dismiss => {
                return Some(
                    self.render_dismiss_held_button(id("dismiss"), run_id, hx, cx)
                        .into_any_element(),
                );
            }
            RowAction::Approve => Some(fv_button(id("approve"), "Approve", true, true, hx).on_click(
                cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.factory_approve_from_view(&RunPaneKey::Page, &act_id, window, cx);
                }),
            )),
            // The questions are answered in the record, so this shows it.
            RowAction::Review => Some(fv_button(id("review"), "Review", true, true, hx).on_click(
                cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.open_factory_review(&act_id, window, cx);
                }),
            )),
            RowAction::Retry => Some(
                fv_button(id("retry"), "Retry", false, true, hx)
                    .when(failed, |d| d.tooltip(tip(RETRY_TIP)))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.factory_retry(&act_id, window, cx);
                    })),
            ),
            // The answer goes in the record's box, so this shows the run
            // with the box focused.
            RowAction::Answer => Some(fv_button(id("answer"), "Answer", true, true, hx).on_click(
                cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.open_factory_view(Some(&act_id), true, window, cx);
                }),
            )),
        };
        button.map(IntoElement::into_any_element)
    }

    /// Held run `e`'s actions, in its row's bar and its record (`prefix`
    /// keeps their ids apart): **Mark ready**, **Dismiss** and **Retry**,
    /// Retry disabled, saying why, for an item while another run of its
    /// idea builds. A run a later run of its task replaced offers no Retry:
    /// verifying it again would work in the worktree the later run owns.
    /// Each acts without choosing the row.
    pub(super) fn render_held_actions(
        &self,
        e: &BoardEntry,
        prefix: &str,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let run = &e.run;
        let run_id = run.id.clone();
        let id = |what: &str| gpui::SharedString::from(format!("{prefix}-{what}-{run_id}"));
        let (ready_id, dismiss_id, retry_id) = (run_id.clone(), run_id.clone(), run_id.clone());
        // While a Mark ready runs, every held action waits for it.
        if self.factory_marking_ready(&run_id) {
            let waiting = |what: &str, label: &'static str| {
                fv_button(id(what), label, false, false, hx).tooltip(tip(MARKING_READY_TIP))
            };
            return div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(waiting("mark-ready", "Mark ready"))
                .child(waiting("dismiss", "Dismiss"))
                .children(held_retry_offered(e).then(|| waiting("held-retry", "Retry")));
        }
        let retry = held_retry_offered(e).then(|| {
            let blocked = self.factory_held_retry_blocked(run);
            let retry = fv_button(id("held-retry"), "Retry", false, blocked.is_none(), hx);
            match blocked {
                Some(why) => retry.tooltip(tip(why)),
                None => retry
                    .tooltip(tip("Verify the change again"))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.factory_retry_held(&retry_id, window, cx);
                    })),
            }
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                fv_button(id("mark-ready"), "Mark ready", true, true, hx)
                    .tooltip(tip("Take the PR out of draft"))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.factory_mark_held_ready(&ready_id, window, cx);
                    })),
            )
            .child(self.render_dismiss_held_button(id("dismiss"), dismiss_id, hx, cx))
            .children(retry)
    }

    /// The **Dismiss** button for a held run (in its full held action bar,
    /// or alone on an archived task's held run). Acts without choosing the
    /// row.
    pub(super) fn render_dismiss_held_button(
        &self,
        id: gpui::SharedString,
        run_id: String,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        fv_button(id, "Dismiss", false, true, hx)
            .tooltip(tip("Clear the hold without changing the PR"))
            .on_click(cx.listener(move |ws, _, _, cx| {
                cx.stop_propagation();
                ws.factory_dismiss_held(&run_id, cx);
            }))
    }

    /// One row of the list: its state dot, its task and time on one line;
    /// its one line and its action on the next; and a note when it cannot
    /// be acted on here. An idea's row takes the group and dot of the item
    /// it is on, and its items follow it, each a row of its own
    /// ([`Self::render_factory_item_row`]). Clicking the row chooses the
    /// run; the action and the PR link act without choosing it.
    #[allow(clippy::too_many_arguments)]
    fn render_factory_row(
        &self,
        view: &FactoryView,
        row: &ListRow,
        places: &std::collections::HashMap<String, usize>,
        now: u64,
        offset: i32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let e = row.entry;
        let idea = !row.items.is_empty();
        let run_id = e.run.id.clone();
        let selected = view.pane.chosen.as_deref() == Some(run_id.as_str());
        let group = row_group(row);
        let color = line_color(group, hx);
        let bp = self.factory_entry_blueprint(e);
        let text = if idea {
            idea_line(bp, row, now)
        } else {
            with_verify_words(&e.run, list_row_line(bp, &e.run, now, places.get(&run_id).copied()), &e.verify_words)
        };
        let completed = matches!(e.run.state, RunState::Completed);
        let indent = px(DOT + DOT_GAP);
        let line = div()
            .id(gpui::SharedString::from(format!("factory-row-line-{run_id}")))
            .min_w_0()
            .text_xs()
            .text_color(color)
            .truncate();
        let pr = pr_url(bp, &e.run).filter(|_| completed);
        let line = match pr {
            Some(url) => {
                let label = match pr_number(&url) {
                    Some(n) => format!("Open PR #{n} in the browser"),
                    None => "Open the PR in the browser".to_string(),
                };
                let accent = hx.accent;
                line.role(gpui::Role::Link)
                    .aria_label(label)
                    .cursor_pointer()
                    .hover(move |d| d.text_color(accent))
                    .tooltip(tip(url.clone()))
                    .on_click(move |_, _, cx| {
                        cx.open_url(&url);
                        cx.stop_propagation();
                    })
            }
            None => match triage_answer(&e.run).filter(|_| completed && !idea) {
                Some(answer) => line.tooltip(tip(answer)),
                // A split idea's line also says why it is several PRs.
                None => match why_several(bp, &e.run).filter(|_| idea) {
                    Some(why) => line.tooltip(tip(format!("{text}\n{why}"))),
                    None => line.tooltip(tip(text.clone())),
                },
            },
        }
        .child(warned_text(text, hx));
        // An idea and its items are one chain: none of them was replaced.
        let note = if self.factory_run_elsewhere(&run_id) {
            Some("(another openOrchestra instance is running it)")
        } else if !e.newest && !completed && !idea && e.run.parent.is_none() {
            Some("replaced by a later run")
        } else {
            None
        };
        // An idea's actions are on its items.
        let action = (!idea).then(|| self.factory_row_button(e, hx, cx)).flatten();
        // While the run is active, a bar of one segment per stage; an
        // idea's items say where it is instead.
        let bar = bp.filter(|_| e.run.is_active() && !idea).map(|bp| {
            let segments = chip_marks(bp, &e.run).into_iter().map(|(_, mark)| {
                let fill = match mark {
                    StageMark::Visited => hx.green,
                    StageMark::Current(CurrentTone::Running) => hx.accent,
                    StageMark::Current(CurrentTone::Waiting) => hx.amber,
                    StageMark::Current(CurrentTone::Failed) => hx.red,
                    StageMark::NotReached => hx.border2,
                };
                div().flex_1().h_full().rounded_full().bg(fill)
            });
            div()
                .flex()
                .flex_none()
                .gap(px(3.0))
                .h(px(4.0))
                .ml(indent)
                .children(segments)
        });
        let choose_id = run_id.clone();
        let id = |what: &str| gpui::SharedString::from(format!("factory-row-{what}-{run_id}"));
        // Hover over the selected row keeps an accent fill: a neutral one
        // would hide the selection just after a click (see `row_hover_bg`).
        let hover = if selected {
            row_hover_bg(hx, true)
        } else {
            hx.surface_hover
        };
        div()
            .id(gpui::SharedString::from(format!("factory-row-{run_id}")))
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .pl(px(6.0))
            .pr_2()
            .py(px(10.0))
            .rounded_md()
            // Every row has the border, so selecting one moves nothing.
            .border_l(px(2.0))
            .border_color(if selected {
                hx.accent
            } else {
                gpui::transparent_black().into()
            })
            .cursor_pointer()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            .hover(move |d| d.bg(hover))
            .on_click(cx.listener(move |ws, _, window, cx| {
                ws.choose_factory_run(&RunPaneKey::Page, &choose_id, window, cx)
            }))
            .when_some(self.factory_row_menu_opener(e, cx), |d, open| {
                d.on_mouse_down(MouseButton::Right, open)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(DOT_GAP))
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .size(px(DOT))
                            .rounded_full()
                            .bg(group_color(group, hx)),
                    )
                    .child(
                        div()
                            .id(id("name"))
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .truncate()
                            .tooltip(tip(e.task_name.clone()))
                            .child(e.task_name.clone()),
                    )
                    .children(self.render_skill_badge(e, hx))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(row_time(&e.run, now, offset)),
                    ),
            )
            .children(bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .pl(indent)
                    // Runs of several repos share the list: each says its
                    // repo first, at its width up to REPO_MAX_W; the line
                    // after it is the one cut short.
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .max_w(px(REPO_MAX_W))
                            .gap_1()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(div().min_w_0().truncate().child(e.repo.clone()))
                            .child(div().flex_none().child("·")),
                    )
                    // An archived task's run is history: it says so after
                    // its repo, and offers no action but, when it failed,
                    // Mark as done from its row's menu.
                    .children(e.archived.then(|| {
                        div()
                            .flex()
                            .flex_none()
                            .gap_1()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child("archived")
                            .child("·")
                    }))
                    // The line is as wide as its text, so a click beside a
                    // PR link chooses the row instead of opening the PR.
                    .child(line)
                    .child(div().flex_1())
                    .children(action),
            )
            .children(note.map(|note| {
                div()
                    .pl(indent)
                    .text_xs()
                    .text_color(hx.tx2)
                    .truncate()
                    .child(note)
            }))
            .into_any_element()
    }

    /// The right-click handler that opens the row menu on run `e`'s row,
    /// when its row offers one ([`Self::factory_row_mark_done`]): only on a
    /// failed run. It does not choose the row.
    fn factory_row_menu_opener(
        &self,
        e: &BoardEntry,
        cx: &mut Context<Self>,
    ) -> Option<impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static> {
        if self.factory_row_mark_done(e) == RowMarkDone::None {
            return None;
        }
        let run_id = e.run.id.clone();
        Some(cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            ws.factory_row_menu = Some(FactoryRowMenu {
                run_id: run_id.clone(),
                x: ev.position.x,
                y: ev.position.y,
            });
            cx.notify();
        }))
    }

    /// The row menu on failed run `run_id`'s row, at `x`, `y`, `width` wide:
    /// its one item, **Mark as done**, acts at once; refused, it is dimmed
    /// with the reason as its tooltip.
    pub(crate) fn render_factory_row_menu(
        &self,
        hx: &HarnessTheme,
        run_id: &str,
        x: Pixels,
        y: Pixels,
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let offer = self
            .factory_board
            .iter()
            .find(|e| e.run.id == run_id)
            .map_or(RowMarkDone::None, |e| self.factory_row_mark_done(e));
        let item = div()
            .id("factory-row-menu-mark-done")
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .whitespace_nowrap()
            .text_color(hx.tx1)
            .child("Mark as done");
        let item = match offer {
            RowMarkDone::Refused(why) => item.opacity(0.5).tooltip(tip(why)),
            _ => {
                let run_id = run_id.to_string();
                item.cursor_pointer()
                    .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.factory_row_menu = None;
                        ws.factory_row_mark_done_click(&run_id, window, cx);
                        cx.notify();
                    }))
            }
        };
        // Same container and mouse-down swallow as the tab context menu:
        // the backdrop closes on mouse-down, which would eat the item's
        // click.
        div()
            .absolute()
            .left(x)
            .top(y)
            .w(px(width))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .child(item)
    }

    /// The **Skill to approve** badge on run `e`'s row, while its
    /// verification skill is asked for up front ([`skill_badge`]).
    fn render_skill_badge(&self, e: &BoardEntry, hx: &HarnessTheme) -> Option<AnyElement> {
        let label = skill_badge(&e.run, self.factory.skill_asks.contains_key(&e.run.id))?;
        Some(
            div()
                .id(gpui::SharedString::from(format!("factory-row-skill-{}", e.run.id)))
                .flex_none()
                .px_1p5()
                .rounded_md()
                .bg(tint(hx.amber, 0.16))
                .text_xs()
                .text_color(hx.amber)
                .tooltip(tip("Its verification skill needs your approval: choose the run to read and approve it"))
                .child(label)
                .into_any_element(),
        )
    }

    /// An item's row under its idea's, indented: `<k> · <title> · <state>`
    /// in its group's colour ([`item_line`], at `place` in line while it is
    /// queued), its action, and the note when another instance drives it.
    /// Clicking it chooses the item, whose own graph and record show.
    fn render_factory_item_row(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        place: Option<usize>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run_id = e.run.id.clone();
        let selected = view.pane.chosen.as_deref() == Some(run_id.as_str());
        let bp = self.factory_entry_blueprint(e);
        let text = item_line(bp, &e.run, place, &e.verify_words);
        let color = line_color(group_of(&e.run), hx);
        let line = div()
            .id(gpui::SharedString::from(format!("factory-item-line-{run_id}")))
            .min_w_0()
            .text_xs()
            .text_color(color)
            .truncate();
        // A built item's line opens its PR, as a run's row does; it is as
        // wide as its text, so a click beside it chooses the item.
        let pr = pr_url(bp, &e.run).filter(|_| e.run.state == RunState::Completed);
        let line = match pr {
            Some(url) => {
                let label = match pr_number(&url) {
                    Some(n) => format!("Open PR #{n} in the browser"),
                    None => "Open the PR in the browser".to_string(),
                };
                let accent = hx.accent;
                line.role(gpui::Role::Link)
                    .aria_label(label)
                    .cursor_pointer()
                    .hover(move |d| d.text_color(accent))
                    .tooltip(tip(format!("{text}\n{url}")))
                    .on_click(move |_, _, cx| {
                        cx.open_url(&url);
                        cx.stop_propagation();
                    })
            }
            None => line.tooltip(tip(text.clone())),
        }
        .child(warned_text(text, hx));
        let action = self.factory_row_button(e, hx, cx);
        let elsewhere = self.factory_run_elsewhere(&run_id);
        let hover = if selected {
            row_hover_bg(hx, true)
        } else {
            hx.surface_hover
        };
        let choose_id = run_id.clone();
        div()
            .id(gpui::SharedString::from(format!("factory-item-{run_id}")))
            .flex()
            .flex_col()
            .flex_none()
            .pl(px(6.0 + DOT + DOT_GAP))
            .pr_2()
            .py(px(5.0))
            .rounded_md()
            .border_l(px(2.0))
            .border_color(if selected {
                hx.accent
            } else {
                gpui::transparent_black().into()
            })
            .cursor_pointer()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            .hover(move |d| d.bg(hover))
            .on_click(cx.listener(move |ws, _, window, cx| {
                ws.choose_factory_run(&RunPaneKey::Page, &choose_id, window, cx)
            }))
            .when_some(self.factory_row_menu_opener(e, cx), |d, open| {
                d.on_mouse_down(MouseButton::Right, open)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(line)
                    .child(div().flex_1())
                    .children(self.render_skill_badge(e, hx))
                    .children(action),
            )
            .children(elsewhere.then(|| {
                div()
                    .text_xs()
                    .text_color(hx.tx2)
                    .truncate()
                    .child("(another openOrchestra instance is running it)")
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::factory::StageAttempt;
    use std::collections::BTreeMap;

    fn run(created: &str, state: RunState, finished: &[Option<&str>]) -> Run {
        Run {
            id: "r".into(),
            task_id: "t".into(),
            request: "r".into(),
            blueprint: "b".into(),
            created_at: created.into(),
            state,
            attempts: finished
                .iter()
                .map(|f| StageAttempt {
                    stage: "spec".into(),
                    attempt: 1,
                    started_at: created.into(),
                    finished_at: f.map(str::to_string),
                    inputs: BTreeMap::new(),
                    result: None,
                    corrections: 0,
                    nudges: 0,
                    tab_id: None,
                    exchanges: Vec::new(),
                    review_answers: Vec::new(),
                    verified_change: None,
                    switch: None,
                })
                .collect(),
            pending_note: None,
            approvals: BTreeMap::new(),
            snapshot_late: false,
            paused: false,
            extra_rounds: Default::default(),
            attempts_at_retry: 0,
            parent: None,
            item: None,
            inherited: Default::default(),
            idea_request: None,
            base: None,
            cut_from: None,
            limit_streak: 0,
            limit_continued_at: None,
            parked_on: None,
            held: None,
            skill_review: None,
            linear_posted: Vec::new(),
            marked_done_at: None,
            git_config: None,
            git_config_refused_at: None,
        }
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_row_says_skill_to_approve_only_for_a_pending_early_review() {
        let running = run("1", RunState::Running { stage: "spec".into() }, &[None]);
        assert_eq!(skill_badge(&running, true), Some("Skill to approve"));
        assert_eq!(skill_badge(&running, false), None);
        // Held for the skill at verify: Needs you says so, not the badge.
        let mut held = run("1", RunState::NeedsYou { stage: "verify".into(), question: "q".into() }, &[None]);
        held.skill_review = Some(::factory::SkillReview {
            source: "kept".into(),
            path: "/s/SKILL.md".into(),
            fingerprint: "f".into(),
        });
        assert_eq!(skill_badge(&held, true), None);
        assert_eq!(skill_badge(&held, false), None);
    }

    #[test]
    fn a_running_row_shows_how_long_the_run_has_gone() {
        let started = (NOW - 125).to_string();
        let r = run(&started, RunState::Running { stage: "spec".into() }, &[None]);
        assert_eq!(row_time(&r, NOW, 0), "2m total");
    }

    #[test]
    fn a_waiting_row_reads_total_too() {
        let started = (NOW - 3600).to_string();
        let approval = run(&started, RunState::AwaitingApproval { stage: "spec".into() }, &[None]);
        assert_eq!(row_time(&approval, NOW, 0), "1h 0m total");
        let asking = RunState::NeedsYou { stage: "spec".into(), question: "q".into() };
        assert_eq!(row_time(&run(&started, asking, &[None]), NOW, 0), "1h 0m total");
    }

    #[test]
    fn a_running_row_line_has_its_progress() {
        let bp = ::factory::Blueprint::builtin();
        let started = (NOW - 7 * 3600 - 12 * 60).to_string();
        let r = run(&started, RunState::Running { stage: "implement".into() }, &[None]);
        assert_eq!(list_row_line(Some(&bp), &r, NOW, None), "implement · 4 of 6");
        assert_eq!(row_time(&r, NOW, 0), "7h 12m total");
    }

    #[test]
    fn a_running_row_line_names_the_stage_alone() {
        let started = (NOW - 125).to_string();
        let r = run(&started, RunState::Running { stage: "implement".into() }, &[None]);
        assert_eq!(list_row_line(None, &r, NOW, None), "implement");
        assert_eq!(row_line(None, &r, NOW), "implement · 2m", "row_line keeps its time");
        let waiting = run(&started, RunState::AwaitingApproval { stage: "spec".into() }, &[None]);
        assert_eq!(list_row_line(None, &waiting, NOW, None), row_line(None, &waiting, NOW));
    }

    #[test]
    fn a_queued_row_line_has_its_place_in_line() {
        let r = run("1", RunState::Queued { since: "5".into() }, &[]);
        assert_eq!(list_row_line(None, &r, NOW, Some(2)), "queued, 2nd in line");
        assert_eq!(list_row_line(None, &r, NOW, None), "queued");
    }

    #[test]
    fn a_stopped_row_shows_when_its_last_attempt_finished() {
        let finished = (NOW - 600).to_string();
        let r = run(
            &(NOW - 3600).to_string(),
            RunState::Failed { stage: "spec".into(), reason: "x".into() },
            &[Some("1"), Some(finished.as_str())],
        );
        assert_eq!(row_time(&r, NOW, 0), display_stamp(&finished, NOW, 0));
    }

    #[test]
    fn an_unfinished_last_attempt_falls_back_to_the_run_start() {
        let created = (NOW - 3600).to_string();
        let failed = RunState::Failed { stage: "spec".into(), reason: "x".into() };
        let r = run(&created, failed, &[None]);
        assert_eq!(row_time(&r, NOW, 0), display_stamp(&created, NOW, 0));
        let none = run(&created, RunState::Completed, &[]);
        assert_eq!(row_time(&none, NOW, 0), display_stamp(&created, NOW, 0));
    }
}
