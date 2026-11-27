//! The stage record under a run's graph in the Factory view, in cards: for
//! the stage awaiting approval, what to review and its open questions to
//! answer; the open stage's attempts, newest first, with their times,
//! corrections, nudges, outcome and exchanges, each attempt's prompt,
//! inputs and result as tabs over one panel of selectable text, and its
//! terminal tab; and, for the stage the run stopped at, the controls that
//! move it on.

use ::factory::{Blueprint, RunState, StageAttempt};

use super::super::*;
use super::factory_view::{
    Expand, FactoryView, RETRY_TIP, ReviewAnswers, board_entry, clear_editor, default_tab,
    defer_factory_sync, fv_button, next_tab, now_secs, worker_label,
};
use crate::workspace::factory::{run_stage, triage_answer};
use crate::workspace::factory_board::{
    Activity, BoardEntry, RowAction, activity, activity_text, attempt_outcome, attempt_times,
    display_stamp, inputs_text, local_offset_secs, pr_url, quiet_count, result_text, stage_about,
};

/// The lines a tab's panel shows before it scrolls.
const EXPANDED_MAX_LINES: usize = 10;
/// A tab's panel's padding (each side).
const PANEL_PAD: f32 = 10.0;
/// The height of an attempt's tab strip.
const TAB_H: f32 = 28.0;
/// The lines a review value shows before it scrolls.
pub(super) const REVIEW_MAX_LINES: usize = 12;
/// An auto-height editor's line (0.875 rem at the buffer's line height).
const EDITOR_LINE_H: f32 = 22.0;
/// A value box's padding and border around its editor.
const VALUE_BOX_CHROME_H: f32 = 10.0;
/// The disabled Approve's tooltip while an answer is not the recommendation.
const CHANGED_ANSWER_TIP: &str = "You changed an answer. Send it so the spec takes it in.";

/// A bordered, read-only box for `editor`, tall enough for `lines` lines.
fn value_box(editor: Entity<Editor>, lines: usize, hx: &HarnessTheme) -> gpui::Div {
    div()
        .max_h(px(lines as f32 * EDITOR_LINE_H + VALUE_BOX_CHROME_H))
        .overflow_hidden()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg0)
        .text_xs()
        .child(editor)
}

/// One of the record's cards, in the look of the app's dialogs.
fn card(hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_1p5()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg1)
}

/// A small, quiet button (an attempt's Open terminal, say): no border, a
/// fill on hover, and on `open` (what it shows is on). A disabled one is
/// dimmed; the caller leaves its click out.
pub(super) fn quiet_button(
    id: impl Into<gpui::SharedString>,
    label: impl Into<gpui::SharedString>,
    enabled: bool,
    open: bool,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id.into())
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded_md()
        .text_xs()
        .text_color(if enabled { hx.tx1 } else { hx.tx2 })
        .when(open, |d| d.bg(hx.surface).text_color(hx.tx0))
        .when(enabled, |d| {
            let (hover, text) = (hx.surface_hover, hx.tx0);
            d.cursor_pointer().hover(move |h| h.bg(hover).text_color(text))
        })
        .child(label)
}

/// One of an attempt's parts as a tab: its text is quiet, and while it is
/// `selected` it is `tx0` over a 2 px accent underline that covers the
/// strip's rule. An unselected one keeps a clear underline so selecting it
/// moves nothing. A disabled one is dimmed; the caller leaves its click out.
fn part_tab(
    id: impl Into<gpui::SharedString>,
    label: &'static str,
    enabled: bool,
    selected: bool,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    // The selected tab keeps its `tx0` under the pointer.
    let (hover, accent) = (if selected { hx.tx0 } else { hx.tx1 }, hx.accent);
    div()
        .id(id.into())
        .role(gpui::Role::Button)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .h(px(TAB_H))
        .px_2()
        .mb(px(-1.0))
        .text_xs()
        .border_b(px(2.0))
        .border_color(if selected { accent } else { gpui::transparent_black().into() })
        .text_color(if selected { hx.tx0 } else { hx.tx2 })
        .when(!enabled, |d| d.opacity(0.6))
        .when(enabled, |d| d.cursor_pointer().hover(move |h| h.text_color(hover)))
        .child(label)
}

/// The one panel under an attempt's tabs, around the selected part's
/// `content`: darker than its card, and tall enough for
/// [`EXPANDED_MAX_LINES`] lines before the content scrolls.
fn tab_panel(content: impl IntoElement, hx: &HarnessTheme) -> gpui::Div {
    div()
        .max_h(px(EXPANDED_MAX_LINES as f32 * EDITOR_LINE_H + 2.0 * PANEL_PAD + 2.0))
        .overflow_hidden()
        .p(px(PANEL_PAD))
        .rounded_lg()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg0)
        .text_xs()
        .child(content)
}

/// The text of part `part` of attempt `index` of run `e`, for its panel; the
/// prompt is read from its kept copy (under `tasks_root`). `None` when there
/// is no such attempt.
fn part_text(
    tasks_root: &std::path::Path,
    e: &BoardEntry,
    index: usize,
    part: Expand,
) -> Option<String> {
    let a = e.run.attempts.get(index)?;
    Some(match part {
        Expand::Prompt => kept_prompt(&::factory::runs_dir(tasks_root, &e.task_slug), &e.run.id, a),
        Expand::Inputs => inputs_text(a),
        Expand::Result => result_text(&e.run, index),
    })
}

/// A read-only, wrapping box of `text` for a tab's panel.
fn part_editor(text: String, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::auto_height(1, EXPANDED_MAX_LINES, window, cx);
        e.set_read_only(true);
        e.set_soft_wrap();
        e.set_text(text, window, cx);
        e
    })
}

/// Bring `editor`'s text to `text` when it differs, keeping any selection
/// in it otherwise.
fn refresh_editor(editor: &Entity<Editor>, text: String, cx: &mut App) {
    if editor.read(cx).text(cx) != text
        && let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton()
    {
        buffer.update(cx, |b, cx| {
            b.set_text(text, cx);
        });
    }
}

/// The prompt tab's panel content: the kept prompt, read when the tab was
/// selected.
fn prompt_content(editor: &Entity<Editor>) -> AnyElement {
    editor.clone().into_any_element()
}

/// The inputs tab's panel content: attempt `a`'s inputs, kept current.
fn inputs_content(editor: &Entity<Editor>, a: &StageAttempt, cx: &mut App) -> AnyElement {
    refresh_editor(editor, inputs_text(a), cx);
    editor.clone().into_any_element()
}

/// The result tab's panel content: what attempt `index` of `run` returned,
/// kept current (a result arrives as the run goes on).
fn result_content(
    editor: &Entity<Editor>,
    run: &::factory::Run,
    index: usize,
    cx: &mut App,
) -> AnyElement {
    refresh_editor(editor, result_text(run, index), cx);
    editor.clone().into_any_element()
}

impl HarnessWorkspace {
    /// The open stage's record for run `e`, drawn from `bp`; its agent
    /// stages are worked by `agent`.
    pub(super) fn render_factory_record(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        bp: &Blueprint,
        agent: &str,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(stage) = view.open_stage.clone() else {
            return div()
                .p_3()
                .text_xs()
                .text_color(hx.tx2)
                .child("Click a stage to see its record")
                .into_any_element();
        };
        let run = &e.run;
        let approval = bp.stage(&stage).is_some_and(|s| run.needs_approval(s));
        let mut about = format!("· {}", worker_label(bp, &stage, agent));
        if approval {
            about.push_str(" · approval required");
        }
        let indexes: Vec<usize> = (0..run.attempts.len())
            .rev()
            .filter(|&i| run.attempts[i].stage == stage)
            .collect();
        let attempts = indexes.len() as u32;
        let blurb = stage_about(bp, &stage);
        let header_row = div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(stage.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child(about),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child(quiet_count(attempts, "attempt").0),
            );
        let header = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .min_w_0()
            .child(header_row)
            .children(blurb.map(|text| div().text_xs().text_color(hx.tx2).child(text)));
        // An answer-only run's answer, where the triage gave it.
        let answer = (stage == "triage"
            && matches!(run.state, RunState::Completed)
            && pr_url(Some(bp), run).is_none())
        .then(|| triage_answer(run))
        .flatten()
        .map(|answer| {
            div()
                .pb_2()
                .text_xs()
                .text_color(hx.tx1)
                .child(format!("answer: {answer}"))
        });
        // The controls and the review are for the stage the run stopped at,
        // while this instance can act on it.
        let action = self.factory_row_action(e);
        let stopped_here = action != RowAction::None && run_stage(run) == stage;
        let review = (stopped_here
            && matches!(run.state, RunState::AwaitingApproval { .. })
            && matches!(action, RowAction::Approve | RowAction::Review))
        .then(|| self.render_factory_review(view, e, hx, cx))
        .flatten();
        let controls = stopped_here
            .then(|| self.render_factory_controls(view, e, action, hx, cx))
            .flatten();
        let rows: Vec<AnyElement> = indexes
            .iter()
            .enumerate()
            .map(|(k, &i)| self.render_factory_attempt(view, e, i, k == 0, hx, cx))
            .collect();
        let attempts_card = (!rows.is_empty() || answer.is_some())
            .then(|| card(hx).gap_0().children(answer).children(rows));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .p_3()
            .child(header)
            .children(review.map(|r| card(hx).child(r)))
            .children(attempts_card)
            .children(controls.map(|c| card(hx).child(c)))
            .into_any_element()
    }

    /// Attempt `index` of run `e`: a line of facts, a strip of tabs with the
    /// selected one's panel under it, and its exchanges. The `first` in its
    /// card has no rule above it.
    fn render_factory_attempt(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        index: usize,
        first: bool,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run = &e.run;
        let a = &run.attempts[index];
        let (now, offset) = (now_secs(), local_offset_secs());
        let stamp = |s: &str| display_stamp(s, now, offset);
        let times = attempt_times(a, now, offset);
        let outcome = attempt_outcome(run, index);
        let outcome_color = if outcome.starts_with("done") {
            hx.green
        } else if outcome.starts_with("failed") {
            hx.red
        } else if outcome == "running" {
            hx.accent
        } else if outcome.starts_with("asked") || outcome.starts_with("stalled") {
            hx.amber
        } else {
            hx.tx2
        };
        let id = |what: &str| gpui::SharedString::from(format!("factory-attempt-{index}-{what}"));

        // Tab: the attempt's tab in the task's member pane, while it is
        // open. A foreman attempt never had one, and gets no button.
        let member = self
            .task_store
            .get(&e.task_id)
            .and_then(|t| t.members.first())
            .map(|m| m.worktree_id.clone());
        let tab_button = a.tab_id.map(|tab_id| {
            let open = member.clone().filter(|worktree_id| {
                let key = a2a_broker::task_member_pane_key(&e.task_id, worktree_id);
                self.factory_tab_open(&key, tab_id)
            });
            match open {
                Some(worktree_id) => {
                    let task_id = e.task_id.clone();
                    quiet_button(id("tab"), "Open terminal", true, false, hx)
                        .tooltip(tip("Show this attempt's tab"))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.open_factory_attempt_tab(&task_id, &worktree_id, tab_id, window, cx)
                        }))
                }
                None => quiet_button(id("tab"), "tab closed", false, false, hx),
            }
        });
        let selected = view.expanded.get(&index);
        let tab = |part: Expand, label: &'static str, cx: &mut Context<Self>| {
            let on = selected.is_some_and(|(p, _)| *p == part);
            part_tab(id(label), label, true, on, hx)
                .aria_selected(on)
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.toggle_factory_expand(index, part, window, cx)
                }))
        };
        let prompt_tab = if view.kept_prompts.contains(&index) {
            tab(Expand::Prompt, "Prompt", cx)
        } else {
            part_tab(id("prompt"), "prompt not kept", false, false, hx)
        };
        let dot = || div().text_color(hx.tx2).child("·");
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .text_xs()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(format!("#{}", a.attempt)),
            )
            .child(div().text_color(hx.tx1).child(times))
            .child(dot())
            .child({
                let (corrections, hot_c) = quiet_count(a.corrections, "correction");
                let (nudges, hot_n) = quiet_count(a.nudges, "nudge");
                let tone = |hot: bool| if hot { hx.tx1 } else { hx.tx2 };
                div()
                    .flex()
                    .gap_1()
                    .child(div().text_color(tone(hot_c)).child(corrections))
                    .child(div().text_color(hx.tx2).child("·"))
                    .child(div().text_color(tone(hot_n)).child(nudges))
            })
            .child(dot())
            .child(div().text_color(outcome_color).child(outcome));
        // Under the current attempt of a running run: what its agent is doing.
        let activity_line = (index + 1 == run.attempts.len())
            .then(|| activity(run, self.factory_agent_watch(&run.id)))
            .flatten()
            .map(|act| {
                let color = match act {
                    Activity::Working => hx.tx1,
                    Activity::Starting | Activity::Quiet(_) => hx.tx2,
                    Activity::Overdue(_) | Activity::Paused => hx.amber,
                };
                // The pause glyph: two short bars. A plain div with no role or
                // label adds nothing to the accessibility tree, so it is
                // decorative.
                let glyph = (act == Activity::Paused).then(|| {
                    let bar = || div().w(px(2.0)).h(px(8.0)).rounded_sm().bg(color);
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(2.0))
                        .child(bar())
                        .child(bar())
                });
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .text_color(color)
                    .children(glyph)
                    .child(activity_text(act))
            });
        let strip = div()
            .flex()
            .items_center()
            .min_w_0()
            .border_b_1()
            .border_color(hx.border)
            .child(prompt_tab)
            .child(tab(Expand::Inputs, "Inputs", cx))
            .child(tab(Expand::Result, "Result", cx))
            .child(div().flex_1())
            .children(tab_button);
        let panel = selected.map(|(part, editor)| {
            let content = match part {
                Expand::Prompt => prompt_content(editor),
                Expand::Inputs => inputs_content(editor, a, cx),
                Expand::Result => result_content(editor, run, index, cx),
            };
            tab_panel(content, hx).mt_1()
        });
        let exchanges = a.exchanges.iter().map(|x| {
            div()
                .flex()
                .flex_col()
                .pl_4()
                .text_xs()
                .child(
                    div()
                        .text_color(hx.amber)
                        .child(format!("asked {}: {}", stamp(&x.asked_at), x.question)),
                )
                .child(
                    div()
                        .text_color(hx.tx1)
                        .child(format!("answered {}: {}", stamp(&x.answered_at), x.answer)),
                )
        });
        let review_answers = a.review_answers.iter().map(|x| {
            let mark = if x.recommended { " (recommended)" } else { "" };
            div()
                .pl_4()
                .text_xs()
                .text_color(hx.tx1)
                .child(format!("{} → {}{mark}", x.question, x.answer))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(!first, |d| d.mt_2().pt_2().border_t_1().border_color(hx.border))
            .child(facts)
            .children(activity_line)
            .child(strip)
            .children(panel)
            .children(exchanges)
            .children(review_answers)
            .into_any_element()
    }

    /// The controls of the stage run `e` stopped at, for its `action` (not
    /// `None`; the caller checks the record is that stage's): feedback and
    /// Approve for an approval, the answer box for a question, Retry for a
    /// stall or a failure.
    fn render_factory_controls(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        action: RowAction,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let run_id = e.run.id.clone();
        let box_for = |label: &'static str, editor: &Entity<Editor>, cx: &mut Context<Self>| {
            super::new_task::task_input(label, editor, true, None, hx, cx)
        };
        let empty = |editor: &Entity<Editor>, cx: &Context<Self>| {
            editor.read(cx).text(cx).trim().is_empty()
        };
        let buttons = div().flex().justify_end().gap_2();
        let controls = match (&e.run.state, action) {
            (RunState::AwaitingApproval { .. }, RowAction::Approve | RowAction::Review) => {
                let note = !empty(&view.feedback, cx);
                let answers = view.answers.as_ref().filter(|a| a.run_id() == run_id);
                let matched = answers.is_none_or(|a| a.matched(cx));
                let any_answer = answers.is_some_and(|a| !a.review_answers(cx).is_empty());
                let send_id = run_id.clone();
                let send_feedback = fv_button("factory-send-feedback", "Send feedback", false, note, hx)
                    .when(note, |d| {
                        d.on_click(cx.listener(move |ws, _, window, cx| {
                            ws.factory_send_from_view(&send_id, false, window, cx)
                        }))
                    });
                let row = if matched {
                    buttons.child(send_feedback).child(
                        fv_button("factory-record-approve", "Approve", true, true, hx).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.factory_approve_review_from_view(&run_id, window, cx)
                            }),
                        ),
                    )
                } else {
                    let can_send = any_answer || note;
                    buttons
                        .child(send_feedback)
                        .child(
                            fv_button("factory-record-approve", "Approve", false, false, hx)
                                .tooltip(tip(CHANGED_ANSWER_TIP)),
                        )
                        .child(
                            fv_button("factory-send-answers", "Send answers", true, can_send, hx)
                                .when(can_send, |d| {
                                    d.on_click(cx.listener(move |ws, _, window, cx| {
                                        ws.factory_send_answers_from_view(&run_id, window, cx)
                                    }))
                                }),
                        )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(box_for("Feedback", &view.feedback, cx))
                    .child(row)
            }
            (RunState::NeedsYou { question, .. }, RowAction::Answer) => {
                let can_send = !empty(&view.answer, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_sm().text_color(hx.tx0).child(question.clone()))
                    .child(box_for("Answer", &view.answer, cx))
                    .child(buttons.child(
                        fv_button("factory-send-answer", "Send answer", true, can_send, hx).when(
                            can_send,
                            |d| {
                                d.on_click(cx.listener(move |ws, _, window, cx| {
                                    ws.factory_send_from_view(&run_id, true, window, cx)
                                }))
                            },
                        ),
                    ))
            }
            (state, RowAction::Retry) => {
                let failed = matches!(state, RunState::Failed { .. });
                buttons.child(
                    fv_button("factory-record-retry", "Retry", false, true, hx)
                        .when(failed, |d| d.tooltip(tip(RETRY_TIP)))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.factory_retry(&run_id, window, cx)
                        })),
                )
            }
            _ => return None,
        };
        Some(controls.into_any_element())
    }

    /// What to review before approving run `e`'s stage: the heading, what
    /// each button does, every output with its value in a read-only box
    /// (and an Open button for a file), and when the run moves on.
    fn render_factory_review(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let review = view.review.as_ref().filter(|r| r.run_id() == e.run.id)?;
        let brief = &review.brief;
        let member = self
            .task_store
            .get(&e.task_id)
            .and_then(|t| t.members.first())
            .map(|m| m.worktree_id.clone());
        let items = brief.items.iter().enumerate().map(|(i, item)| {
            let open = item.path.clone().zip(member.clone()).map(|(path, worktree_id)| {
                let task_id = e.task_id.clone();
                fv_button(
                    gpui::SharedString::from(format!("factory-review-open-{i}")),
                    "Open",
                    false,
                    true,
                    hx,
                )
                .tooltip(tip("Open this file in the task's editor"))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.open_factory_review_file(&task_id, &worktree_id, &path, window, cx)
                }))
            });
            let value = match review.editors.get(i).cloned().flatten() {
                Some(editor) => value_box(editor, REVIEW_MAX_LINES, hx),
                None => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child(if item.value.is_some() {
                        "…"
                    } else {
                        "not given"
                    }),
            };
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .flex_none()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(item.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(hx.tx2)
                                .child(item.description.clone()),
                        )
                        .children(open),
                )
                .child(value)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx0)
                        .child(brief.heading.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(hx.tx1)
                        .child(brief.actions.clone()),
                )
                .children(items)
                .children(
                    view.answers
                        .as_ref()
                        .filter(|a| a.run_id() == e.run.id)
                        .map(|a| self.render_factory_questions(a, hx, cx)),
                )
                .children(brief.moves_on_when.as_ref().map(|when| {
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(format!("Moves on when: {when}"))
                }))
                .into_any_element(),
        )
    }

    /// A card per open question: the question, the recommendation and why,
    /// a button per option (the picked one accented) and an "Other…" box
    /// whose text, when there is some, is the answer instead.
    fn render_factory_questions(
        &self,
        answers: &ReviewAnswers,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cards = answers.questions().iter().enumerate().map(|(i, q)| {
            let other = answers.other_text(i, cx);
            // A suggested answer that is not one of the options is offered
            // as one.
            let mut options = q.options.clone();
            if let Some(r) = &q.recommended
                && !options.contains(r)
            {
                options.push(r.clone());
            }
            let buttons = options.into_iter().enumerate().map(|(j, option)| {
                let picked = other.is_none() && answers.chosen[i].as_deref() == Some(option.as_str());
                fv_button(
                    gpui::SharedString::from(format!("factory-question-{i}-option-{j}")),
                    option.clone(),
                    picked,
                    true,
                    hx,
                )
                .aria_selected(picked)
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.pick_factory_answer(i, &option, window, cx)
                }))
            });
            let recommended = q.recommended.as_ref().map(|r| {
                let text = match &q.why {
                    Some(why) => format!("Recommended: {r} — {why}"),
                    None => format!("Recommended: {r}"),
                };
                div().text_xs().text_color(hx.tx2).child(text)
            });
            let other_box = answers.other[i]
                .as_ref()
                .map(|editor| super::new_task::task_input("Other…", editor, false, None, hx, cx));
            div()
                .id(gpui::SharedString::from(format!("factory-question-{i}")))
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(hx.border)
                .bg(hx.bg0)
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx0)
                        .child(q.question.clone()),
                )
                .children(recommended)
                .child(div().flex().flex_wrap().gap_1().children(buttons))
                .children(other_box)
        });
        div().flex().flex_col().gap_1p5().children(cards)
    }

    /// Pick `option` as the answer to open question `index` of the chosen
    /// run, emptying its "Other…" box.
    fn pick_factory_answer(
        &mut self,
        index: usize,
        option: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(answers) = self.factory_view.as_mut().and_then(|v| v.answers.as_mut()) else {
            return;
        };
        let Some(chosen) = answers.chosen.get_mut(index) else {
            return;
        };
        *chosen = Some(option.to_string());
        if let Some(editor) = answers.other.get(index).cloned().flatten() {
            editor.update(cx, |e, cx| e.set_text("", window, cx));
        }
        cx.notify();
    }

    /// The record's **Approve**: with open questions, approve with their
    /// answers (refused unless every one is the recommendation); without,
    /// approve as the list does.
    fn factory_approve_review_from_view(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answers = self
            .factory_view
            .as_ref()
            .and_then(|v| v.answers.as_ref())
            .filter(|a| a.run_id() == run_id);
        let Some(answers) = answers else {
            self.factory_approve_from_view(run_id, window, cx);
            return;
        };
        if !answers.matched(cx) {
            return;
        }
        let answers = answers.review_answers(cx);
        if self.factory_approve_with(run_id, answers, window, cx) {
            self.factory_review_taken(run_id, cx);
        }
    }

    /// **Send answers**: the chosen run's answers to its open questions,
    /// with the feedback box's text as a note, rerun the stage. With no
    /// answer given, the note alone is sent as feedback; with neither,
    /// nothing happens.
    fn factory_send_answers_from_view(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &self.factory_view else {
            return;
        };
        let note = view.feedback.read(cx).text(cx).trim().to_string();
        let answers = view
            .answers
            .as_ref()
            .filter(|a| a.run_id() == run_id)
            .map(|a| a.review_answers(cx))
            .unwrap_or_default();
        let taken = match (answers.is_empty(), note.is_empty()) {
            (true, true) => return,
            (true, false) => self.factory_send_feedback(run_id, &note, window, cx),
            (false, _) => {
                let note = (!note.is_empty()).then_some(note.as_str());
                self.factory_send_answers(run_id, answers, note, window, cx)
            }
        };
        // A refused send keeps the answers and the note, to send again.
        if taken {
            self.factory_review_taken(run_id, cx);
        }
        cx.notify();
    }

    /// Run `run_id`'s review was acted on: its feedback draft and answers
    /// are moot.
    fn factory_review_taken(&mut self, run_id: &str, cx: &mut App) {
        self.factory_draft_taken(run_id);
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        if view.chosen.as_deref() != Some(run_id) {
            return;
        }
        clear_editor(&view.feedback.clone(), cx);
        if view.answers.as_ref().is_some_and(|a| a.run_id() == run_id) {
            view.answers = None;
        }
    }

    /// The review's **Open**: leave the view for the task's member
    /// `worktree_id` and open `path` (relative to its worktree) there.
    fn open_factory_review_file(
        &mut self,
        task_id: &str,
        worktree_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(
            Selection::Task {
                task_id: task_id.to_string(),
                member_id: Some(worktree_id.to_string()),
            },
            window,
            cx,
        );
        self.open_in_editor(path.to_string(), None, window, cx);
    }

    /// A click on tab `part` of attempt `index` of the chosen run: select it,
    /// or close its panel when it is the selected one ([`next_tab`]). The
    /// prompt is read from its kept copy now, once.
    pub(crate) fn toggle_factory_expand(
        &mut self,
        index: usize,
        part: Expand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tasks_root = self.data_dir.join("tasks");
        let Some(view) = &self.factory_view else {
            return;
        };
        let current = view.expanded.get(&index).map(|(p, _)| *p);
        let editor = match next_tab(current, part) {
            None => None,
            Some(part) => {
                let Some(text) = view
                    .chosen
                    .as_deref()
                    .and_then(|id| board_entry(&self.factory_board, id))
                    .and_then(|e| part_text(&tasks_root, e, index, part))
                else {
                    return;
                };
                Some((part, part_editor(text, window, cx)))
            }
        };
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        match editor {
            Some(tab) => {
                view.expanded.insert(index, tab);
            }
            None => {
                view.expanded.remove(&index);
            }
        }
        // A tab picked or closed by hand is never overridden by a default.
        view.tabs_defaulted = true;
        cx.notify();
    }

    /// Set the tabs of the chosen run's open stage's attempts to their
    /// defaults ([`default_tab`]): the newest one's result, else its kept
    /// prompt; none for the others. Choosing another run or stage closes
    /// every tab; the default is then given once, as soon as the newest
    /// attempt has something to show (it may not have started, or kept its
    /// prompt, yet), unless a tab was picked or closed by hand first. With
    /// no `window` to make the panel's box in, it is given as soon as the
    /// current update is over.
    pub(super) fn sync_factory_tabs(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let tasks_root = self.data_dir.join("tasks");
        let Some(view) = &self.factory_view else {
            return;
        };
        let Some(key) = view.chosen.clone().zip(view.open_stage.clone()) else {
            return;
        };
        let fresh = view.tabs_for.as_ref() != Some(&key);
        if !fresh && view.tabs_defaulted {
            return;
        }
        let entry = board_entry(&self.factory_board, &key.0);
        let tab = entry.and_then(|e| {
            let i = e.run.attempts.iter().rposition(|a| a.stage == key.1)?;
            let a = &e.run.attempts[i];
            let part = default_tab(true, a.result.is_some(), view.kept_prompts.contains(&i))?;
            Some((i, part))
        });
        if let Some(view) = self.factory_view.as_mut()
            && fresh
        {
            view.expanded.clear();
            view.tabs_for = Some(key.clone());
            view.tabs_defaulted = false;
        }
        let Some((index, part)) = tab else {
            return;
        };
        let Some(window) = window else {
            defer_factory_sync(cx);
            return;
        };
        let Some(text) = board_entry(&self.factory_board, &key.0)
            .and_then(|e| part_text(&tasks_root, e, index, part))
        else {
            return;
        };
        let editor = part_editor(text, window, cx);
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        view.expanded.insert(index, (part, editor));
        view.tabs_defaulted = true;
    }

    /// Send the feedback box's text (`answer` false) or the answer box's on
    /// run `run_id`, emptying the box once it is taken. Nothing happens
    /// when it is blank.
    fn factory_send_from_view(
        &mut self,
        run_id: &str,
        answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &self.factory_view else {
            return;
        };
        // With open questions, feedback carries the answers too.
        if !answer && view.answers.as_ref().is_some_and(|a| a.run_id() == run_id) {
            if !view.feedback.read(cx).text(cx).trim().is_empty() {
                self.factory_send_answers_from_view(run_id, window, cx);
            }
            return;
        }
        let editor = if answer {
            view.answer.clone()
        } else {
            view.feedback.clone()
        };
        let text = editor.read(cx).text(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        let taken = if answer {
            self.factory_answer(run_id, &text, window, cx)
        } else {
            self.factory_send_feedback(run_id, &text, window, cx)
        };
        // A refused send keeps the text, to send again or copy.
        if taken {
            editor.update(cx, |e, cx| e.set_text("", window, cx));
            self.factory_draft_taken(run_id);
        }
        cx.notify();
    }

    /// The record's and the run header's **Open terminal**: leave
    /// the view for the task's member `worktree_id` and make tab `tab_id`
    /// active there, if it is still open.
    pub(super) fn open_factory_attempt_tab(
        &mut self,
        task_id: &str,
        worktree_id: &str,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = a2a_broker::task_member_pane_key(task_id, worktree_id);
        self.select(
            Selection::Task {
                task_id: task_id.to_string(),
                member_id: Some(worktree_id.to_string()),
            },
            window,
            cx,
        );
        if self.factory_tab_open(&key, tab_id) {
            self.activate_tab(tab_id, window, cx);
        }
    }
}

/// The kept copy of attempt `a`'s prompt, or why there is none.
fn kept_prompt(runs_dir: &std::path::Path, run_id: &str, a: &StageAttempt) -> String {
    let path = ::factory::kept_prompt_path(runs_dir, run_id, &a.stage, a.attempt);
    std::fs::read_to_string(&path).unwrap_or_else(|e| format!("prompt not kept ({e})"))
}
