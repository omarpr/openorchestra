//! The Factory view: every factory run, the chosen run's graph and the
//! clicked stage's record, filling the middle of the window. It is a flag
//! over the center, the way Settings is an overlay flag: while it is set the
//! center draws this view instead of the selected task's tabs, the tool panel
//! is hidden, and nothing keyed on the selection changes, so closing it
//! returns to the task. Not persisted.
//!
//! This file holds the view's state, opening and closing, its board refresh
//! and the two-column frame. The run list and the run pane drawn here are
//! stand-ins for the full list, graph and stage record.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::super::*;
use crate::workspace::factory::run_stage;
use crate::workspace::factory_board::{
    BoardEntry, Group, factory_summary, group_of, grouped, load_board, local_offset_secs, row_line,
    runs_summary,
};

/// How often an open view re-reads every run from disk, for the runs other
/// openOrchestra instances drive (this one's own saves refresh it at once).
const BOARD_REFRESH: Duration = Duration::from_secs(5);

/// The run list's width; the run's graph and record take the rest.
const LIST_W: f32 = 250.0;

/// A part of an attempt in the stage record that can be expanded in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
// Expanded by the stage record, which replaces the stand-in run pane.
#[allow(dead_code)]
pub(crate) enum Expand {
    Prompt,
    Inputs,
    Result,
}

pub(crate) struct FactoryView {
    /// The run shown on the right, by id.
    pub chosen: Option<String>,
    /// The stage whose record is open under the graph.
    pub open_stage: Option<String>,
    /// Which parts of which attempts (by index into the run's attempts)
    /// are expanded. Cleared when another run is chosen.
    pub expanded: HashSet<(usize, Expand)>,
    /// Every run of every non-archived task, as last read from disk.
    pub board: Vec<BoardEntry>,
    /// When `board` was read.
    // Read by the run list's elapsed times.
    #[allow(dead_code)]
    pub refreshed: Instant,
    /// The feedback box for a stage awaiting approval.
    pub feedback: Entity<Editor>,
    /// The answer box for an agent's question.
    pub answer: Entity<Editor>,
    /// The view's own focus: where the keyboard goes while it is open and
    /// nothing in it is focused, so keys never reach the hidden tab.
    focus: FocusHandle,
    /// The [`BOARD_REFRESH`] loop. Dropped, and so stopped, with the view.
    _refresh: gpui::Task<()>,
}

impl FactoryView {
    fn entry(&self, run_id: &str) -> Option<&BoardEntry> {
        self.board.iter().find(|e| e.run.id == run_id)
    }

    /// Show run `run_id` (or none) on the right with its current stage's
    /// record open.
    fn choose(&mut self, run_id: Option<String>) {
        self.open_stage = run_id
            .as_deref()
            .and_then(|id| self.entry(id))
            .map(|e| run_stage(&e.run))
            .filter(|stage| !stage.is_empty());
        self.chosen = run_id;
        self.expanded.clear();
    }
}

/// The run the list shows first: the top row of its first group.
fn first_listed(board: &[BoardEntry]) -> Option<String> {
    grouped(board)
        .first()
        .and_then(|(_, rows)| rows.first())
        .map(|e| e.run.id.clone())
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A multi-line box for the view's feedback and answer, made the way the
/// New Task dialog makes its brief.
fn note_editor(
    placeholder: &str,
    window: &mut Window,
    cx: &mut Context<HarnessWorkspace>,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::auto_height(3, 8, window, cx);
        e.set_placeholder_text(placeholder, window, cx);
        e
    })
}

impl HarnessWorkspace {
    fn factory_board_from_disk(&self) -> Vec<BoardEntry> {
        load_board(&self.data_dir.join("tasks"), self.task_store.tasks())
    }

    /// Open the Factory view, or bring it to `run_id` when it is open:
    /// choose `run_id` (else, on first opening, the first listed run) and
    /// open its current stage. `focus_answer` puts the keyboard in the
    /// answer box, for an agent's question.
    pub(crate) fn open_factory_view(
        &mut self,
        run_id: Option<&str>,
        focus_answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening = self.factory_view.is_none();
        if opening {
            let feedback = note_editor("What should change before you approve?", window, cx);
            let answer = note_editor("Your answer…", window, cx);
            let refresh = cx.spawn(async move |ws, cx| {
                loop {
                    cx.background_executor().timer(BOARD_REFRESH).await;
                    if ws
                        .update(cx, |ws, cx| ws.refresh_factory_board(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.factory_view = Some(FactoryView {
                chosen: None,
                open_stage: None,
                expanded: HashSet::new(),
                board: Vec::new(),
                refreshed: Instant::now(),
                feedback,
                answer,
                focus: cx.focus_handle(),
                _refresh: refresh,
            });
        }
        self.reload_factory_board();
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        let named = run_id
            .filter(|id| view.entry(id).is_some())
            .map(str::to_string);
        if let Some(id) = named {
            view.choose(Some(id));
        } else if opening {
            view.choose(first_listed(&view.board));
        }
        if focus_answer {
            window.focus(&view.answer.focus_handle(cx), cx);
        } else if opening {
            window.focus(&view.focus, cx);
        }
        self.menu = None;
        cx.notify();
    }

    /// Close the Factory view; the keyboard goes back to the active pane.
    /// Nothing happens when it is not open.
    pub(crate) fn close_factory_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_view.take().is_none() {
            return;
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Re-read the open view's board from disk and repaint.
    pub(crate) fn refresh_factory_board(&mut self, cx: &mut Context<Self>) {
        if self.factory_view.is_some() {
            self.reload_factory_board();
            cx.notify();
        }
    }

    /// [`Self::refresh_factory_board`] without the repaint, for callers that
    /// notify themselves. With no run chosen (the board was empty), or the
    /// chosen one gone from it (its task was archived), the first listed
    /// run is chosen.
    pub(crate) fn reload_factory_board(&mut self) {
        if self.factory_view.is_none() {
            return;
        }
        let board = self.factory_board_from_disk();
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        view.board = board;
        view.refreshed = Instant::now();
        if view
            .chosen
            .as_deref()
            .is_none_or(|id| view.entry(id).is_none())
        {
            view.choose(first_listed(&view.board));
        }
    }

    /// Show run `run_id` on the right.
    pub(crate) fn choose_factory_run(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if let Some(view) = self.factory_view.as_mut()
            && view.chosen.as_deref() != Some(run_id)
        {
            view.choose(Some(run_id.to_string()));
            cx.notify();
        }
    }

    /// Where the keyboard goes while the view is open: stays where it is
    /// inside the view, else the view itself. `false` when it is closed.
    pub(crate) fn focus_factory_view(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(view) = &self.factory_view else {
            return false;
        };
        if !view.focus.contains_focused(window, cx) {
            window.focus(&view.focus, cx);
        }
        true
    }

    /// The sidebar Factory entry's need-you count and second line. From the
    /// open view's board; with the view closed, from the runs this session
    /// has in memory, since reading every run from disk is too slow for
    /// every frame.
    pub(crate) fn factory_entry_summary(&self) -> (usize, String) {
        let (now, offset) = (now_secs(), local_offset_secs());
        match &self.factory_view {
            Some(view) => factory_summary(&view.board, now, offset),
            None => runs_summary(
                self.factory_live_runs()
                    .filter(|r| self.task_store.get(&r.task_id).is_some_and(|t| !t.archived)),
                now,
                offset,
            ),
        }
    }

    /// The empty state's **Start a factory run**: the New Task dialog with
    /// "Run as factory" ticked, on the selected task's project, else the
    /// first project.
    pub(crate) fn start_factory_run_from_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = match &self.selection {
            Selection::Task { task_id, .. } => {
                self.task_store.get(task_id).map(|t| t.home_repo.clone())
            }
            _ => None,
        };
        let project = selected
            .filter(|name| self.data.repos.iter().any(|r| &r.name == name))
            .or_else(|| self.data.repos.first().map(|r| r.name.clone()));
        let Some(project) = project else {
            return;
        };
        self.new_task_repos = vec![project.clone()];
        self.new_task_home = project.clone();
        self.new_target_repo = project;
        self.open_new_task(window, cx);
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.factory = true;
        }
    }

    /// The view, in place of the center while it is open.
    pub(crate) fn render_factory_view(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = &self.factory_view else {
            return div().into_any_element();
        };
        let frame = div()
            .id("factory-view")
            .track_focus(&view.focus)
            .flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(hx.bg0);
        if view.board.is_empty() {
            return frame
                .child(self.render_factory_empty(hx, cx))
                .into_any_element();
        }
        frame
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(LIST_W))
                    .h_full()
                    .min_h_0()
                    .bg(hx.bg1)
                    .border_r_1()
                    .border_color(hx.border)
                    .child(self.render_factory_list(view, hx, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .child(self.render_factory_run(view, hx, cx)),
            )
            .into_any_element()
    }

    fn render_factory_empty(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx1)
                    .child("No factory runs yet"),
            )
            .child(
                div()
                    .id("factory-start-run")
                    .role(gpui::Role::Button)
                    .aria_label("Start a factory run")
                    .mt_2()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(tint(hx.accent, 0.16))
                    .text_sm()
                    .text_color(hx.accent)
                    .cursor_pointer()
                    .hover(|d| d.bg(tint(hx.accent, 0.24)))
                    .on_click(
                        cx.listener(|ws, _, window, cx| ws.start_factory_run_from_view(window, cx)),
                    )
                    .child("Start a factory run"),
            )
    }

    /// Stand-in run list: every run, grouped, each row choosing its run.
    fn render_factory_list(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = view
            .board
            .iter()
            .filter(|e| group_of(&e.run) == Group::Running)
            .count();
        let now = now_secs();
        let mut list = div()
            .id("factory-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_1()
            .pb_2();
        for (_, rows) in grouped(&view.board) {
            for e in rows {
                let selected = view.chosen.as_deref() == Some(e.run.id.as_str());
                let id = e.run.id.clone();
                list = list.child(
                    div()
                        .id(gpui::SharedString::from(format!(
                            "factory-row-{}",
                            e.run.id
                        )))
                        .flex()
                        .flex_col()
                        .flex_none()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |d| d.bg(selected_row_bg(hx)))
                        .hover({
                            let bg = row_hover_bg(hx, selected);
                            move |d| d.bg(bg)
                        })
                        .on_click(cx.listener(move |ws, _, _, cx| ws.choose_factory_run(&id, cx)))
                        .child(
                            div()
                                .text_sm()
                                .text_color(hx.tx0)
                                .truncate()
                                .child(e.task_name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(hx.tx2)
                                .truncate()
                                .child(row_line(&e.run, now)),
                        ),
                );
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
                            .text_color(hx.tx2)
                            .child("FACTORY"),
                    )
                    .when(running > 0, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child(format!("{running} running")),
                        )
                    }),
            )
            .child(list)
            .into_any_element()
    }

    /// Stand-in run pane: the chosen run's header, and the answer or
    /// feedback box when the run waits on one, so the run bar's Answer has
    /// a box to focus.
    fn render_factory_run(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(e) = view.chosen.as_deref().and_then(|id| view.entry(id)) else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(hx.tx2)
                .child("Choose a run")
                .into_any_element();
        };
        let box_for = |label: &'static str, editor: &Entity<Editor>, cx: &mut Context<Self>| {
            super::new_task::task_input(label, editor, true, None, hx, cx)
        };
        let waiting_box = match &e.run.state {
            ::factory::RunState::NeedsYou { question, .. } if e.run.is_asking() => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().text_color(hx.tx0).child(question.clone()))
                    .child(box_for("Answer", &view.answer, cx)),
            ),
            ::factory::RunState::AwaitingApproval { .. } => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(box_for("Feedback", &view.feedback, cx)),
            ),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(hx.border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .child(e.task_name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(format!("task {} · {}", e.task_name, e.run.blueprint)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .p_3()
                    .text_xs()
                    .text_color(hx.tx2)
                    .when_some(view.open_stage.clone(), |d, stage| d.child(stage))
                    .children(waiting_box),
            )
            .into_any_element()
    }
}
