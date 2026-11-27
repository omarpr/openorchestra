//! The Factory view: every factory run, the chosen run's graph and the
//! clicked stage's record, filling the middle of the window. It is a flag
//! over the center, the way Settings is an overlay flag: while it is set the
//! center draws this view instead of the selected task's tabs, the tool panel
//! is hidden, and nothing keyed on the selection changes, so closing it
//! returns to the task. Not persisted.
//!
//! The board it shows, every run read from disk, is the workspace's
//! (`factory_board`), shared with the sidebar's Factory entry so the two
//! always agree. This file holds the view's state, opening and closing, the
//! board's refresh, the run list and the run's header and graph; the graph's
//! geometry and painting are `factory_graph`'s, the stage record under it
//! `factory_record`'s.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use ::factory::{Blueprint, OpenQuestion, ReviewAnswer, RunState, layout, reruns_for};

use super::super::*;
use super::factory_graph::{GraphGeometry, graph_geometry, paint_edges, with_loose_stages};
use crate::workspace::factory::{run_stage, triage_answer};
use crate::workspace::factory_board::{
    ReviewBrief, answers_match, review_brief,
    BoardEntry, CurrentTone, Group, RowAction, StageMark, factory_summary, group_header, group_of,
    grouped, load_board, local_offset_secs, pr_number, pr_url, row_action, row_line,
    stage_attempts, stage_mark, stage_status,
};

/// How often the board is re-read from disk while the view is open, for the
/// runs other openOrchestra instances drive (this one's own saves refresh
/// it at once).
const BOARD_REFRESH: Duration = Duration::from_secs(5);

/// The run list's width; the run's graph and record take the rest.
const LIST_W: f32 = 250.0;

/// The space around the graph.
const GRAPH_PAD: f32 = 10.0;

/// A failed run's Retry tooltip.
pub(super) const RETRY_TIP: &str =
    "Reruns the stage with this run's own prompt. To use a changed prompt, start a new run.";

/// A part of an attempt in the stage record that can be expanded in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Expand {
    Prompt,
    Inputs,
    Result,
}

/// The workflow the chosen run's graph is drawn from, read once per run so
/// the view's refresh does not parse it again.
pub(super) struct DrawnWorkflow {
    run_id: String,
    pub(super) blueprint: Blueprint,
    /// No workflow of the run's own could be read: this is the app's
    /// current one, read again on every refresh in case the run gets one.
    pub(super) current: bool,
}

/// The review brief of the chosen run's stage awaiting approval, with a
/// read-only box for each output's value.
pub(super) struct ReviewView {
    run_id: String,
    pub(super) brief: ReviewBrief,
    /// One per item, `None` for an item with no value (or whose box could
    /// not be made yet: the next sync tries again).
    pub(super) editors: Vec<Option<Entity<Editor>>>,
}

/// The reviewer's answers to the open questions of the chosen run's
/// attempt awaiting approval. Kept across the view's refreshes, and made
/// afresh for another run or attempt.
pub(super) struct ReviewAnswers {
    run_id: String,
    /// The attempt (by index into the run's attempts) they answer.
    attempt: usize,
    questions: Vec<OpenQuestion>,
    /// Each question's picked option, preset to its recommendation.
    pub(super) chosen: Vec<Option<String>>,
    /// Each question's "Other…" box, `None` until it could be made (the
    /// next sync tries again).
    pub(super) other: Vec<Option<Entity<Editor>>>,
}

impl ReviewAnswers {
    pub(super) fn run_id(&self) -> &str {
        &self.run_id
    }

    pub(super) fn questions(&self) -> &[OpenQuestion] {
        &self.questions
    }

    /// Question `i`'s "Other…" text, trimmed, when there is some.
    pub(super) fn other_text(&self, i: usize, cx: &App) -> Option<String> {
        let editor = self.other.get(i)?.as_ref()?;
        let text = editor.read(cx).text(cx).trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// Each question's answer: its "Other…" text when there is some, else
    /// its picked option.
    pub(super) fn answers(&self, cx: &App) -> Vec<Option<String>> {
        (0..self.questions.len())
            .map(|i| self.other_text(i, cx).or_else(|| self.chosen[i].clone()))
            .collect()
    }

    /// Whether every answer is its question's recommendation.
    pub(super) fn matched(&self, cx: &App) -> bool {
        answers_match(&self.questions, &self.answers(cx))
    }

    /// The answers given, for the run; a question left unanswered is left
    /// out.
    pub(super) fn review_answers(&self, cx: &App) -> Vec<ReviewAnswer> {
        self.questions
            .iter()
            .zip(self.answers(cx))
            .filter_map(|(q, answer)| {
                let answer = answer?;
                Some(ReviewAnswer {
                    question: q.question.clone(),
                    recommended: q.recommended.as_deref() == Some(answer.as_str()),
                    answer,
                })
            })
            .collect()
    }
}

pub(crate) struct FactoryView {
    /// The run shown on the right, by id.
    pub chosen: Option<String>,
    /// The stage whose record is open under the graph.
    pub open_stage: Option<String>,
    /// The expanded parts of attempts (by index into the run's attempts),
    /// each a read-only box of its text. Cleared when another run is
    /// chosen.
    pub expanded: HashMap<(usize, Expand), Entity<Editor>>,
    /// The feedback box for a stage awaiting approval.
    pub feedback: Entity<Editor>,
    /// The answer box for an agent's question.
    pub answer: Entity<Editor>,
    /// The chosen run's workflow.
    pub(super) drawn: Option<DrawnWorkflow>,
    /// The chosen run's attempts (by index) whose prompt was kept.
    pub(super) kept_prompts: HashSet<usize>,
    /// What to review before approving the chosen run, while it waits.
    pub(super) review: Option<ReviewView>,
    /// The answers to its open questions, while it waits with some.
    pub(super) answers: Option<ReviewAnswers>,
    /// Runs on the board, not loaded here, whose lease another
    /// openOrchestra instance holds: they get its note and no action.
    locked_elsewhere: HashSet<String>,
    /// The view's own focus: where the keyboard goes while it is open and
    /// nothing in it is focused, so keys never reach the hidden tab.
    focus: FocusHandle,
    /// The [`BOARD_REFRESH`] loop. Dropped, and so stopped, with the view.
    _refresh: gpui::Task<()>,
}

impl FactoryView {
    /// Show run `run_id` (or none) on the right with its current stage's
    /// record open. Moving to another run empties the feedback and answer
    /// boxes, so a draft typed for one run is never sent to another.
    fn choose(&mut self, board: &[BoardEntry], run_id: Option<String>, cx: &mut App) {
        if self.chosen != run_id {
            clear_editor(&self.feedback, cx);
            clear_editor(&self.answer, cx);
        }
        self.open_stage = run_id
            .as_deref()
            .and_then(|id| board_entry(board, id))
            .map(|e| run_stage(&e.run))
            .filter(|stage| !stage.is_empty());
        self.chosen = run_id;
        self.expanded.clear();
        self.kept_prompts.clear();
        self.review = None;
        self.answers = None;
    }
}

/// Empty `editor` without a window (its buffer's text is replaced).
pub(super) fn clear_editor(editor: &Entity<Editor>, cx: &mut App) {
    if let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() {
        buffer.update(cx, |b, cx| {
            b.set_text("", cx);
        });
    }
}

pub(super) fn board_entry<'a>(board: &'a [BoardEntry], run_id: &str) -> Option<&'a BoardEntry> {
    board.iter().find(|e| e.run.id == run_id)
}

/// The run the list shows first: the top row of its first group.
fn first_listed(board: &[BoardEntry]) -> Option<String> {
    grouped(board)
        .first()
        .and_then(|(_, rows)| rows.first())
        .map(|e| e.run.id.clone())
}

pub(super) fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Who works `stage` of `bp`: `app` for the foreman, else `agent`.
pub(super) fn worker_label(bp: &Blueprint, stage: &str, agent: &str) -> String {
    match bp.stage(stage) {
        Some(s) if bp.is_foreman(s) => "app".to_string(),
        _ => agent.to_string(),
    }
}

/// The view's small buttons, in the run bar's look. A disabled one is
/// dimmed; the caller leaves its click out.
pub(super) fn fv_button(
    id: impl Into<gpui::SharedString>,
    label: impl Into<gpui::SharedString>,
    primary: bool,
    enabled: bool,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let (border, text) = match (enabled, primary) {
        (false, _) => (hx.border, hx.tx2),
        (true, true) => (hx.accent, hx.accent),
        (true, false) => (hx.border2, hx.tx1),
    };
    div()
        .id(id.into())
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded_md()
        .text_xs()
        .border_1()
        .border_color(border)
        .when(enabled && primary, |d| d.bg(tint(hx.accent, 0.16)))
        .text_color(text)
        .when(enabled, |d| {
            let hover = hx.surface_hover;
            d.cursor_pointer().hover(move |h| h.bg(hover))
        })
        .child(label)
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

impl ReviewView {
    pub(super) fn run_id(&self) -> &str {
        &self.run_id
    }
}

/// A read-only, selectable box showing `text`.
fn review_editor(text: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::auto_height(1, super::factory_record::REVIEW_MAX_LINES, window, cx);
        e.set_read_only(true);
        e.set_soft_wrap();
        e.set_text(text, window, cx);
        e
    })
}

/// An open question's single-line "Other…" box.
fn other_editor(window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::single_line(window, cx);
        e.set_placeholder_text("Other…", window, cx);
        e
    })
}

impl HarnessWorkspace {
    /// Open the Factory view, or bring it to `run_id` when it is open:
    /// choose `run_id` (else, on first opening, the first listed run) and
    /// open its current stage. A run already chosen keeps its open stage
    /// and expanded parts. `focus_answer` opens the current stage and puts
    /// the keyboard in its answer box, for an agent's question.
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
                expanded: HashMap::new(),
                feedback,
                answer,
                drawn: None,
                kept_prompts: HashSet::new(),
                review: None,
                answers: None,
                locked_elsewhere: HashSet::new(),
                focus: cx.focus_handle(),
                _refresh: refresh,
            });
        }
        self.reload_factory_board(cx);
        let board = &self.factory_board;
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        let named = run_id
            .filter(|id| board_entry(board, id).is_some())
            .map(str::to_string);
        if let Some(id) = named {
            if view.chosen.as_deref() != Some(id.as_str()) {
                view.choose(board, Some(id), cx);
            }
        } else if opening {
            view.choose(board, first_listed(board), cx);
        }
        if focus_answer {
            view.open_stage = view
                .chosen
                .as_deref()
                .and_then(|id| board_entry(board, id))
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            window.focus(&view.answer.focus_handle(cx), cx);
        } else if opening {
            window.focus(&view.focus, cx);
        }
        self.sync_factory_view(Some(window), cx);
        self.menu = None;
        cx.notify();
    }

    /// **Review**: open the view on run `run_id` with the record of the
    /// stage it waits at showing, to answer its open questions there.
    pub(crate) fn open_factory_review(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_factory_view(Some(run_id), false, window, cx);
        let board = &self.factory_board;
        if let Some(view) = self.factory_view.as_mut()
            && view.chosen.as_deref() == Some(run_id)
        {
            view.open_stage = board_entry(board, run_id)
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            cx.notify();
        }
    }

    // Every way out so far selects a task or project, and `select` closes
    // the view itself; this is for leaving it without moving anywhere.
    #[allow(dead_code)]
    /// Close the Factory view; the keyboard goes back to the active pane.
    /// Nothing happens when it is not open.
    pub(crate) fn close_factory_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_view.take().is_none() {
            return;
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Re-read the board from disk and repaint.
    pub(crate) fn refresh_factory_board(&mut self, cx: &mut Context<Self>) {
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// [`Self::refresh_factory_board`] without the repaint, for callers that
    /// notify themselves: once the workspace is built, after every save of a
    /// run, and on opening the view. In an open view, with no run chosen
    /// (the board was empty) or the chosen one gone from it (its task was
    /// archived), the first listed run is chosen.
    pub(crate) fn reload_factory_board(&mut self, cx: &mut App) {
        self.factory_board = load_board(&self.data_dir.join("tasks"), self.task_store.tasks());
        let board = &self.factory_board;
        if let Some(view) = self.factory_view.as_mut()
            && view
                .chosen
                .as_deref()
                .is_none_or(|id| board_entry(board, id).is_none())
        {
            view.choose(board, first_listed(board), cx);
        }
        self.sync_factory_view(None, cx);
    }

    /// Bring the open view's reads of the disk up to date: which runs
    /// another instance holds, and for the chosen run, the workflow its
    /// graph is drawn from (its own, loaded or saved, else the app's current
    /// one) and which of its attempts kept their prompt.
    fn sync_factory_view(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if self.factory_view.is_none() {
            return;
        }
        let tasks_root = self.data_dir.join("tasks");
        // Only a task's newest unfinished run offers an action; one this
        // instance has loaded answers from its own lease instead.
        let locked: HashSet<String> = self
            .factory_board
            .iter()
            .filter(|e| {
                e.newest
                    && !matches!(e.run.state, RunState::Completed)
                    && !self.factory_run_loaded(&e.run.id)
            })
            .filter(|e| {
                let runs_dir = ::factory::runs_dir(&tasks_root, &e.task_slug);
                ::factory::run_locked_elsewhere(&runs_dir, &e.run.id).unwrap_or_else(|err| {
                    log::warn!("could not probe the lease on factory run {}: {err}", e.run.id);
                    false
                })
            })
            .map(|e| e.run.id.clone())
            .collect();
        if let Some(view) = self.factory_view.as_mut() {
            view.locked_elsewhere = locked;
        }
        let Some(view) = &self.factory_view else {
            return;
        };
        let Some(e) = view
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
        else {
            if let Some(view) = self.factory_view.as_mut() {
                view.drawn = None;
                view.kept_prompts.clear();
                view.review = None;
                view.answers = None;
            }
            return;
        };
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &e.task_slug);
        let stale = view
            .drawn
            .as_ref()
            .is_none_or(|d| d.run_id != e.run.id || d.current);
        let drawn = stale.then(|| {
            let own = self.factory_run_blueprint(&e.run.id).cloned().or_else(|| {
                ::factory::load_blueprint_snapshot(&runs_dir, &e.run.id)
                    .ok()
                    .flatten()
            });
            DrawnWorkflow {
                run_id: e.run.id.clone(),
                current: own.is_none(),
                blueprint: own.unwrap_or_else(|| self.factory.blueprint.clone()),
            }
        });
        let kept: HashSet<usize> = e
            .run
            .attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                ::factory::kept_prompt_path(&runs_dir, &e.run.id, &a.stage, a.attempt).is_file()
            })
            .map(|(i, _)| i)
            .collect();
        // The files the brief offers to open are looked for here, never in
        // render.
        let worktree = self.factory_run_cwd(&e.run.id).map(Path::to_path_buf).or_else(|| {
            let member = self.task_store.get(&e.task_id)?.members.first()?;
            Some(member.path.clone())
        });
        let brief = drawn
            .as_ref()
            .map(|d| &d.blueprint)
            .or(view.drawn.as_ref().map(|d| &d.blueprint))
            .and_then(|bp| review_brief(bp, &e.run, worktree.as_deref()));
        let run_id = e.run.id.clone();
        let attempt = e.run.attempts.len().saturating_sub(1);
        if let Some(view) = self.factory_view.as_mut() {
            if drawn.is_some() {
                view.drawn = drawn;
            }
            view.kept_prompts = kept;
        }
        self.sync_review(run_id, attempt, brief, window, cx);
    }

    /// Make the chosen run's cached review brief `brief`, keeping each
    /// value's box (and any selection in it) and setting its text only when
    /// the value changed; and keep the answers to its open questions while
    /// they are for the same `attempt` and questions.
    fn sync_review(
        &mut self,
        run_id: String,
        attempt: usize,
        brief: Option<ReviewBrief>,
        mut window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        let Some(brief) = brief else {
            view.review = None;
            view.answers = None;
            return;
        };
        let old = view.review.take().filter(|r| r.run_id == run_id);
        let mut editors = Vec::with_capacity(brief.items.len());
        for (i, item) in brief.items.iter().enumerate() {
            let Some(value) = &item.value else {
                editors.push(None);
                continue;
            };
            let kept = old
                .as_ref()
                .and_then(|r| r.editors.get(i))
                .cloned()
                .flatten()
                .filter(|_| old.as_ref().is_some_and(|r| r.brief.items[i].name == item.name));
            let editor = match kept {
                Some(editor) => {
                    if editor.read(cx).text(cx) != *value
                        && let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton()
                    {
                        buffer.update(cx, |b, cx| {
                            b.set_text(value.as_str(), cx);
                        });
                    }
                    Some(editor)
                }
                None => window.as_deref_mut().map(|w| review_editor(value, w, cx)),
            };
            editors.push(editor);
        }
        let mut missing = brief
            .items
            .iter()
            .zip(&editors)
            .any(|(item, editor)| item.value.is_some() && editor.is_none());
        view.answers = match brief.questions.as_ref().filter(|q| !q.is_empty()) {
            None => None,
            Some(questions) => {
                let kept = view.answers.take().filter(|a| {
                    a.run_id == run_id && a.attempt == attempt && a.questions == *questions
                });
                let mut answers = kept.unwrap_or_else(|| ReviewAnswers {
                    run_id: run_id.clone(),
                    attempt,
                    questions: questions.clone(),
                    chosen: questions.iter().map(|q| q.recommended.clone()).collect(),
                    other: vec![None; questions.len()],
                });
                for slot in answers.other.iter_mut().filter(|slot| slot.is_none()) {
                    *slot = window.as_deref_mut().map(|w| other_editor(w, cx));
                }
                missing |= answers.other.iter().any(Option::is_none);
                Some(answers)
            }
        };
        view.review = Some(ReviewView {
            run_id,
            brief,
            editors,
        });
        if missing {
            // No window to make the boxes in (a save path, the timer): do it
            // as soon as the current update is over.
            cx.defer(|cx| {
                if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<HarnessWorkspace>()) {
                    let _ = handle.update(cx, |ws, window, cx| {
                        ws.sync_factory_view(Some(window), cx);
                        cx.notify();
                    });
                }
            });
        }
    }

    /// Show run `run_id` on the right.
    pub(crate) fn choose_factory_run(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.factory_view.as_mut()
            && view.chosen.as_deref() != Some(run_id)
        {
            view.choose(&self.factory_board, Some(run_id.to_string()), cx);
            self.sync_factory_view(Some(window), cx);
            cx.notify();
        }
    }

    /// Open `stage`'s record under the graph.
    fn open_factory_stage(&mut self, stage: &str, cx: &mut Context<Self>) {
        if let Some(view) = self.factory_view.as_mut() {
            view.open_stage = Some(stage.to_string());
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

    /// The sidebar Factory entry's need-you count and second line, from the
    /// board the view shows.
    pub(crate) fn factory_entry_summary(&self) -> (usize, String) {
        factory_summary(&self.factory_board, now_secs(), local_offset_secs())
    }

    /// Whether another openOrchestra instance drives run `run_id`: this one
    /// has it loaded without its lease, or found the lease taken when it
    /// last read the board.
    fn factory_run_elsewhere(&self, run_id: &str) -> bool {
        if self.factory_run_loaded(run_id) {
            return !self.factory_run_held(run_id);
        }
        self.factory_view
            .as_ref()
            .is_some_and(|v| v.locked_elsewhere.contains(run_id))
    }

    /// Whether this instance may act on run `run_id`: no other instance
    /// drives it (a run that is not loaded is loaded by the action).
    fn factory_acts_here(&self, run_id: &str) -> bool {
        !self.factory_run_elsewhere(run_id)
    }

    /// Approve run `run_id` from the view; approving the chosen run empties
    /// its feedback box, whose draft the approval made moot.
    pub(super) fn factory_approve_from_view(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_approve(run_id, window, cx) {
            return;
        }
        if let Some(view) = &self.factory_view
            && view.chosen.as_deref() == Some(run_id)
        {
            clear_editor(&view.feedback.clone(), cx);
        }
    }

    /// The one action `e`'s row and its current stage's record offer.
    pub(super) fn factory_row_action(&self, e: &BoardEntry) -> RowAction {
        row_action(&e.run, self.factory_acts_here(&e.run.id), e.newest)
    }

    /// The display name of the agent task `task_id`'s stages run.
    pub(super) fn factory_agent(&self, task_id: &str) -> String {
        self.task_store
            .get(task_id)
            .map(|t| agent_display(&t.agent_kind))
            .unwrap_or_default()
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
        self.preset_new_task_approvals();
    }

    /// The view, in place of the center while it is open.
    pub(crate) fn render_factory_view(
        &self,
        hx: &HarnessTheme,
        window: &Window,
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
        if self.factory_board.is_empty() {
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
                    .child(self.render_factory_run(view, hx, window, cx)),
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

    /// The run list: every run, grouped under `NEEDS YOU (n)`-style headers.
    fn render_factory_list(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = self
            .factory_board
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
                list = list.child(self.render_factory_row(view, e, now, hx, cx));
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

    /// One run's row: its task, its one line, a note when it cannot be
    /// acted on here, and its action. Clicking the row chooses the run; the
    /// action and the PR link act without choosing it.
    fn render_factory_row(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        now: u64,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run_id = e.run.id.clone();
        let selected = view.chosen.as_deref() == Some(run_id.as_str());
        let color = match group_of(&e.run) {
            Group::NeedsYou => hx.amber,
            Group::Running => hx.accent,
            Group::Failed => hx.red,
            Group::Done => hx.tx2,
        };
        let text = row_line(&e.run, now);
        let completed = matches!(e.run.state, RunState::Completed);
        let line = div()
            .id(gpui::SharedString::from(format!("factory-row-line-{run_id}")))
            .min_w_0()
            .text_xs()
            .text_color(color)
            .truncate();
        let pr = pr_url(&e.run).filter(|_| completed);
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
        let choose_id = run_id.clone();
        div()
            .id(gpui::SharedString::from(format!("factory-row-{run_id}")))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            .hover({
                let bg = row_hover_bg(hx, selected);
                move |d| d.bg(bg)
            })
            .on_click(cx.listener(move |ws, _, window, cx| ws.choose_factory_run(&choose_id, window, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .truncate()
                            .child(e.task_name.clone()),
                    )
                    .child(line)
                    .children(note.map(|note| {
                        div()
                            .text_xs()
                            .text_color(hx.tx2)
                            .truncate()
                            .child(note)
                    })),
            )
            .children(action)
            .into_any_element()
    }

    /// The width the graph may take: the window less the sidebar, the run
    /// list and the graph's own margin. The tool panel is hidden while the
    /// view is open.
    fn factory_graph_width(&self, window: &Window) -> f32 {
        let mut w = f32::from(window.viewport_size().width);
        if self.prefs.sidebar_open {
            w -= self.prefs.sidebar_width + SPLITTER_W;
        }
        w - LIST_W - 1.0 - 2.0 * GRAPH_PAD
    }

    /// The chosen run: its header, its graph and the open stage's record.
    fn render_factory_run(
        &self,
        view: &FactoryView,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(e) = view
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
        else {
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
        let (bp, current) = match view.drawn.as_ref().filter(|d| d.run_id == e.run.id) {
            Some(d) => (&d.blueprint, d.current),
            None => (&self.factory.blueprint, true),
        };
        let note = if e.run.snapshot_late {
            Some("workflow saved when this run was reloaded")
        } else if current {
            Some("drawn from the current workflow")
        } else {
            None
        };
        let agent = self.factory_agent(&e.task_id);
        let l = with_loose_stages(
            layout(bp, &reruns_for(bp, Some(&e.run))),
            e.run.attempts.iter().map(|a| a.stage.as_str()),
        );
        let geom = graph_geometry(&l, &e.run.path(), px(self.factory_graph_width(window)));
        let task_id = e.task_id.clone();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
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
                                    .child(e.task_name.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(hx.tx2)
                                    .child(format!("· task {} · {}", e.task_name, e.run.blueprint)),
                            ),
                    )
                    .children(note.map(|note| div().text_xs().text_color(hx.tx2).child(note))),
            )
            .child(
                fv_button("factory-open-task", "Open task", false, true, hx).on_click(cx.listener(
                    move |ws, _, window, cx| {
                        ws.select(
                            Selection::Task {
                                task_id: task_id.clone(),
                                member_id: None,
                            },
                            window,
                            cx,
                        )
                    },
                )),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(header)
            .child(self.render_factory_graph(view, e, bp, &geom, &agent, hx, cx))
            .child(
                div()
                    .id("factory-record")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .bg(hx.bg1)
                    .border_t_1()
                    .border_color(hx.border)
                    .child(self.render_factory_record(view, e, bp, &agent, hx, cx)),
            )
            .into_any_element()
    }

    /// The run's graph: its routes painted on a canvas, a hover target with
    /// the route's `when` at the middle of each, loop labels, and a
    /// clickable box per stage. Scrolls sideways when it does not fit.
    #[allow(clippy::too_many_arguments)]
    fn render_factory_graph(
        &self,
        view: &FactoryView,
        e: &BoardEntry,
        bp: &Blueprint,
        geom: &GraphGeometry,
        agent: &str,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = geom.scale();
        let size = geom.size();
        let edges = geom.edges.clone();
        let (taken_color, idle_color) = (hx.green, hx.border2);
        let routes = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                paint_edges(&edges, bounds.origin, s, taken_color, idle_color, window)
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let hover_r = px(6.0);
        let targets = geom.edges.iter().enumerate().filter_map(|(i, edge)| {
            let when = edge.when.clone()?;
            let m = edge.midpoint();
            Some(
                div()
                    .id(gpui::SharedString::from(format!("factory-edge-{i}")))
                    .absolute()
                    .left(m.x - hover_r)
                    .top(m.y - hover_r)
                    .size(hover_r * 2.0)
                    .rounded_full()
                    .tooltip(tip(when)),
            )
        });
        let labels = geom.edges.iter().filter_map(|edge| {
            let label = edge.label?;
            let at = edge.label_origin(s);
            Some(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .text_size(px(9.0 * s))
                    .line_height(px(11.0 * s))
                    .text_color(if edge.taken { hx.green } else { hx.tx2 })
                    .child(label),
            )
        });
        let boxes = geom.boxes.iter().map(|(stage, b)| {
            let mark = stage_mark(&e.run, stage);
            let (edge, fill, status_color) = match mark {
                StageMark::Current(tone) => {
                    let c = match tone {
                        CurrentTone::Running => hx.accent,
                        CurrentTone::Waiting => hx.amber,
                        CurrentTone::Failed => hx.red,
                    };
                    (c, tint(c, 0.14), c)
                }
                StageMark::Visited => (hx.green, tint(hx.green, 0.10), hx.green),
                StageMark::NotReached => (hx.border2, hx.bg1, hx.tx2),
            };
            let worker = worker_label(bp, stage, agent);
            let attempts = stage_attempts(&e.run, stage);
            let worker_line = if attempts > 1 {
                format!("{worker} · {attempts} attempts")
            } else {
                worker.clone()
            };
            let open = view.open_stage.as_deref() == Some(stage.as_str());
            let click = stage.clone();
            div()
                .id(gpui::SharedString::from(format!("factory-stage-{stage}")))
                .role(gpui::Role::Button)
                .aria_label(format!("{stage} stage"))
                .aria_selected(open)
                .absolute()
                .left(b.origin.x)
                .top(b.origin.y)
                .w(b.size.width)
                .h(b.size.height)
                .flex()
                .flex_col()
                .justify_center()
                .overflow_hidden()
                .px(px(8.0 * s))
                .rounded(px(6.0 * s))
                .border_color(edge)
                .when(matches!(mark, StageMark::Current(_)), |d| d.border_2())
                .when(!matches!(mark, StageMark::Current(_)), |d| d.border_1())
                .bg(if open { tint(hx.accent, 0.18) } else { fill })
                .cursor_pointer()
                .hover({
                    let bg = tint(hx.accent, 0.24);
                    move |d| d.bg(bg)
                })
                .on_click(cx.listener(move |ws, _, _, cx| ws.open_factory_stage(&click, cx)))
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0 * s))
                        .line_height(px(13.0 * s))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(if mark == StageMark::NotReached {
                            hx.tx2
                        } else {
                            hx.tx0
                        })
                        .child(stage.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(9.0 * s))
                        .line_height(px(11.0 * s))
                        .text_color(hx.tx2)
                        .child(worker_line),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(9.0 * s))
                        .line_height(px(11.0 * s))
                        .text_color(status_color)
                        .child(stage_status(&e.run, stage, &worker)),
                )
        });
        div()
            .id("factory-graph")
            .flex_none()
            .w_full()
            .overflow_x_scroll()
            .p(px(GRAPH_PAD))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(size.width)
                    .h(size.height)
                    .child(routes)
                    .children(targets)
                    .children(labels)
                    .children(boxes),
            )
            .into_any_element()
    }
}
