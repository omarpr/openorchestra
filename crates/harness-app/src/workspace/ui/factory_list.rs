//! The Factory view's run list: every factory run, grouped under
//! `Needs you (n)`-style headers, one row each with a state dot, the task,
//! its one line, its time and its action.

use ::factory::{Run, RunState};

use super::super::*;
use super::factory_view::{FactoryView, RETRY_TIP, fv_button, now_secs};
use crate::workspace::factory::triage_answer;
use crate::workspace::factory_board::{
    BoardEntry, CurrentTone, Group, RowAction, StageMark, chip_marks, display_stamp, elapsed_text,
    group_header, group_of, grouped, local_offset_secs, pr_number, pr_url, progress_label, row_line,
};

/// A row's state dot.
const DOT: f32 = 8.0;
/// The gap between the dot and the text beside it.
const DOT_GAP: f32 = 8.0;
/// The most a row's repo name takes before it is cut short.
const REPO_MAX_W: f32 = 110.0;

/// The colour of `group`: its row's dot and the run header's state pill.
pub(super) fn group_color(group: Group, hx: &HarnessTheme) -> Rgba {
    match group {
        Group::NeedsYou => hx.amber,
        Group::Running => hx.accent,
        Group::Failed => hx.red,
        Group::Done => hx.green,
    }
}

/// The run header's state pill.
pub(super) fn group_label(group: Group) -> &'static str {
    match group {
        Group::NeedsYou => "Needs you",
        Group::Running => "Running",
        Group::Failed => "Failed",
        Group::Done => "Done",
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
/// is not known, since the row's time is beside it.
fn list_row_line(bp: Option<&::factory::Blueprint>, run: &Run, now_secs: u64) -> String {
    match &run.state {
        RunState::Running { stage } => bp
            .map(|bp| progress_label(bp, run))
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| stage.clone()),
        _ => row_line(bp, run, now_secs),
    }
}

impl HarnessWorkspace {
    /// The run list: every run, grouped under `Needs you (n)`-style headers.
    pub(super) fn render_factory_list(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (now, offset) = (now_secs(), local_offset_secs());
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
            for e in rows {
                list = list.child(self.render_factory_row(view, e, now, offset, hx, cx));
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
                    ),
            )
            .child(list)
            .into_any_element()
    }

    /// One run's row: its state dot, its task and time on one line; its one
    /// line and its action on the next; and a note when it cannot be acted
    /// on here. Clicking the
    /// row chooses the run; the action and the PR link act without choosing
    /// it.
    fn render_factory_row(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        now: u64,
        offset: i32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run_id = e.run.id.clone();
        let selected = view.chosen.as_deref() == Some(run_id.as_str());
        let group = group_of(&e.run);
        let color = match group {
            Group::NeedsYou => hx.amber,
            Group::Running => hx.accent,
            Group::Failed => hx.red,
            Group::Done => hx.tx2,
        };
        let bp = self.factory_entry_blueprint(e);
        let text = list_row_line(bp, &e.run, now);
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
            None => match triage_answer(&e.run).filter(|_| completed) {
                Some(answer) => line.tooltip(tip(answer)),
                None => line.tooltip(tip(text.clone())),
            },
        }
        .child(text);
        let note = if self.factory_run_elsewhere(&run_id) {
            Some("(another openOrchestra instance is running it)")
        } else if !e.newest && !completed {
            Some("replaced by a later run")
        } else {
            None
        };
        let failed = matches!(e.run.state, RunState::Failed { .. });
        let id = |what: &str| gpui::SharedString::from(format!("factory-row-{what}-{run_id}"));
        let act_id = run_id.clone();
        let action = match self.factory_row_action(e) {
            RowAction::None => None,
            RowAction::Approve => Some(fv_button(id("approve"), "Approve", true, true, hx).on_click(
                cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.factory_approve_from_view(&act_id, window, cx);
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
        // While the run is active, a bar of one segment per stage.
        let bar = bp.filter(|_| e.run.is_active()).map(|bp| {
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
            .on_click(cx.listener(move |ws, _, window, cx| ws.choose_factory_run(&choose_id, window, cx)))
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
                    // its repo, and offers no action.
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
        }
    }

    const NOW: u64 = 1_800_000_000;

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
        assert_eq!(list_row_line(Some(&bp), &r, NOW), "implement · 4 of 5");
        assert_eq!(row_time(&r, NOW, 0), "7h 12m total");
    }

    #[test]
    fn a_running_row_line_names_the_stage_alone() {
        let started = (NOW - 125).to_string();
        let r = run(&started, RunState::Running { stage: "implement".into() }, &[None]);
        assert_eq!(list_row_line(None, &r, NOW), "implement");
        assert_eq!(row_line(None, &r, NOW), "implement · 2m", "row_line keeps its time");
        let waiting = run(&started, RunState::AwaitingApproval { stage: "spec".into() }, &[None]);
        assert_eq!(list_row_line(None, &waiting, NOW), row_line(None, &waiting, NOW));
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
