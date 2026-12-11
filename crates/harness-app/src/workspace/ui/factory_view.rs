//! The Factory view: every factory run, the chosen run's graph and the
//! clicked stage's record, filling the middle of the window. It is a flag
//! over the center, the way Settings is an overlay flag: while it is set the
//! center draws this view instead of the selected task's tabs, the tool panel
//! is hidden, and nothing keyed on the selection changes, so closing it
//! returns to the task. Not persisted.
//!
//! The board it shows, every run read from disk, is the workspace's
//! (`factory_board`), shared with the sidebar's Factory entry so the two
//! always agree. This file holds the view's state, opening and closing and
//! the board's refresh; the run list is `factory_list`'s, the graph's
//! geometry and painting `factory_graph`'s, the stage record under it
//! `factory_record`'s. The run header, its controls and menus and the graph
//! drawing are `factory_run_render`'s.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use ::factory::{
    Blueprint, OpenQuestion, ReviewAnswer, Run, RunState,
};

use super::super::*;
use super::factory_record::{new_markdown, refresh_markdown};
use super::factory_run_render::{mark_done_offered, menu_offered};
use super::factory_skill::SkillCardView;
use super::rail::factory_list_in_panel;
use crate::workspace::factory::{chain_allows_mark_done, run_stage, skill_store, stage_agent_named, workflow_named};
use crate::workspace::factory_board::{
    BoardEntry, task_runs, EntryWorkflow, ReviewBrief, RowAction, RowMarkDone, answers_match,
    row_mark_done,
    grouped, idea_items, keep_chosen, local_offset_secs,
    newest_waiting,
    review_brief, row_action, row_line, tile_risk,
};
use crate::workspace::factory_load::{
    BoardRead, BoardRequest, GraphKey, LoadDone, LoadStart, Memo, SkillRequest, read_board,
};

/// How often the board is re-read from disk while the view, or a task's
/// Factory tab, is on screen, for the runs other openOrchestra instances
/// drive (this one's own saves refresh it at once).
pub(crate) const BOARD_REFRESH: Duration = Duration::from_secs(5);

/// The run list's width; the run's graph and record take the rest.
pub(super) const LIST_W: f32 = 280.0;

/// The space around the graph.
pub(super) const GRAPH_PAD: f32 = 10.0;

/// The edge and fill of a stage box in a run's graph, given whether it is
/// the open stage: it keeps its state colour edge (the ring marks it) and
/// takes the raised fill.
pub(super) fn open_stage_colors(open: bool, edge: Rgba, fill: Rgba, raised: Rgba) -> (Rgba, Rgba) {
    if open { (edge, raised) } else { (edge, fill) }
}

/// A failed run's Retry tooltip.
pub(super) const RETRY_TIP: &str =
    "Reruns the stage with this run's own prompt. To use a changed prompt, start a new run.";

/// The confirm **Mark as done** asks first, with **Cancel** and **Mark as
/// done**.
pub(super) const MARK_DONE_QUESTION: &str =
    "Mark this run as done? Its agent is stopped and the run won't continue.";

/// A part of an attempt in the stage record, shown as one of its tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Expand {
    Prompt,
    Inputs,
    Result,
}

/// The tab an attempt shows after a click on `clicked` while `current` is
/// selected: clicking the selected tab closes its panel, any other switches
/// to it.
pub(super) fn next_tab(current: Option<Expand>, clicked: Expand) -> Option<Expand> {
    (current != Some(clicked)).then_some(clicked)
}

/// Whether attempt `index` of the open stage shows its parts, `newest`
/// being the stage's newest attempt: a hand toggle (`toggled`) wins, else
/// only the newest is open.
pub(super) fn attempt_open(index: usize, newest: usize, toggled: Option<bool>) -> bool {
    toggled.unwrap_or(index == newest)
}

/// The tab an attempt starts with when its run or stage is chosen: the
/// `newest` of the open stage shows its result when it has one, else its
/// prompt when it was kept; any other starts with none.
pub(super) fn default_tab(newest: bool, has_result: bool, prompt_kept: bool) -> Option<Expand> {
    match (newest, has_result, prompt_kept) {
        (false, _, _) => None,
        (true, true, _) => Some(Expand::Result),
        (true, false, true) => Some(Expand::Prompt),
        (true, false, false) => None,
    }
}

/// Bring the open Factory view's reads up to date, with the window to make
/// its boxes in, as soon as the current update is over: for the callers that
/// have none (a save path, the timer).
pub(super) fn defer_factory_sync(cx: &mut App) {
    cx.defer(|cx| {
        if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<HarnessWorkspace>()) {
            let _ = handle.update(cx, |ws, window, cx| {
                ws.sync_factory_view(Some(window), cx);
                cx.notify();
            });
        }
    });
}

/// Where the workflow a run's graph is drawn from came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkflowSource {
    /// The run's own.
    Own,
    /// The app's current one: the run has none of its own.
    Current,
    /// The app's current one: the run's own could not be read.
    Unreadable,
}

/// The note under the run header about the workflow its graph is drawn
/// from, if any.
pub(super) fn workflow_note(source: WorkflowSource, snapshot_late: bool) -> Option<&'static str> {
    match source {
        WorkflowSource::Unreadable => Some("this run's saved workflow could not be read"),
        _ if snapshot_late => Some("workflow saved when this run was reloaded"),
        WorkflowSource::Current => Some("drawn from the current workflow"),
        WorkflowSource::Own => None,
    }
}

/// The workflow the chosen run's graph is drawn from, read once per run so
/// the view's refresh does not parse it again.
pub(super) struct DrawnWorkflow {
    pub(super) run_id: String,
    pub(super) blueprint: Blueprint,
    /// Not the run's own (`Current`, `Unreadable`): this is the app's
    /// current one, taken again on every refresh in case the run's reads.
    pub(super) source: WorkflowSource,
}

/// The review brief of the chosen run's stage awaiting approval, with each
/// output's value as formatted text.
pub(super) struct ReviewView {
    run_id: String,
    pub(super) brief: ReviewBrief,
    /// One per item, `None` for an item with no value.
    pub(super) values: Vec<Option<Entity<markdown::Markdown>>>,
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
    /// The text each "Other…" box starts with when it is made: a draft
    /// kept from when the view was last left.
    other_seed: Vec<String>,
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

/// Where a run is, for its drafts: its attempts, the current attempt's
/// answered questions and its state. A draft written at one point is moot
/// once the run moves past it (a new attempt, an answer given in place, an
/// approval).
type DraftPoint = (usize, usize, RunState);

fn draft_point(run: &Run) -> DraftPoint {
    let exchanges = run.current().map_or(0, |a| a.exchanges.len());
    (run.attempts.len(), exchanges, run.state.clone())
}

/// The answers to a run's open questions as the view held them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AnswersDraft {
    /// The attempt (by index) they answer.
    attempt: usize,
    questions: Vec<OpenQuestion>,
    chosen: Vec<Option<String>>,
    /// Each "Other…" box's text.
    other: Vec<String>,
}

impl AnswersDraft {
    /// Each question still has its recommendation and no "Other…" text:
    /// nothing to keep.
    fn is_default(&self) -> bool {
        self.other.iter().all(|o| o.trim().is_empty())
            && self
                .questions
                .iter()
                .zip(&self.chosen)
                .all(|(q, c)| *c == q.recommended)
    }
}

/// What the view held for one run when it was left or another run was
/// chosen: the feedback and answer boxes' text and the open questions'
/// answers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunDraft {
    point: DraftPoint,
    feedback: String,
    answer: String,
    answers: Option<AnswersDraft>,
}

impl RunDraft {
    fn is_empty(&self) -> bool {
        self.feedback.trim().is_empty() && self.answer.trim().is_empty() && self.answers.is_none()
    }
}

/// The Factory view's place and drafts, kept on the workspace so they
/// outlive the view: opening it again (after Open, Tab or a sidebar click)
/// comes back to the run last chosen with what was typed for it.
#[derive(Debug, Default)]
pub(crate) struct FactoryDrafts {
    /// The run last chosen in the view.
    last_chosen: Option<String>,
    runs: HashMap<String, RunDraft>,
}

impl FactoryDrafts {
    /// Keep `draft` for run `run_id`. An empty one keeps nothing, and
    /// never wipes one kept: a pane takes its run's draft as it chooses the
    /// run, so a draft kept then is another pane's (the page's, or a task
    /// Factory tab's), left there since.
    fn put(&mut self, run_id: &str, draft: RunDraft) {
        if !draft.is_empty() {
            self.runs.insert(run_id.to_string(), draft);
        }
    }

    /// Run `run`'s draft, taken out; `None` (and it is dropped) once the
    /// run moved past where it was written.
    fn take(&mut self, run: &Run) -> Option<RunDraft> {
        self.runs
            .remove(&run.id)
            .filter(|d| d.point == draft_point(run))
    }

    /// Run `run_id`'s draft was sent or made moot.
    fn drop_run(&mut self, run_id: &str) {
        self.runs.remove(run_id);
    }
}

/// Which run pane a click or a sync acts on: the Factory page's, or the
/// Factory tab's of task `task_id`. Handlers capture the key of the pane
/// they were drawn in and reach it through
/// [`HarnessWorkspace::run_pane_mut`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RunPaneKey {
    /// The Factory page's ([`FactoryView::pane`]).
    Page,
    /// Task `task_id`'s Factory tab's (`HarnessWorkspace::task_run_panes`).
    Task(String),
}

/// The run pane `key` names: the page's (`page`, while the page is open)
/// or a task's from `tasks`. A free function over the two fields, so
/// callers can hold the board while they change the pane.
pub(super) fn pane_mut<'a>(
    page: Option<&'a mut RunPane>,
    tasks: &'a mut HashMap<String, RunPane>,
    key: &RunPaneKey,
) -> Option<&'a mut RunPane> {
    match key {
        RunPaneKey::Page => page,
        RunPaneKey::Task(task_id) => tasks.get_mut(task_id),
    }
}

/// The terminal a double-click on a stage's box goes to: tab `tab_id` in
/// the pane set of task `task_id`'s member `worktree_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StageTerminal {
    pub task_id: String,
    pub worktree_id: String,
    pub tab_id: u64,
}

/// Why a double-clicked stage has no terminal to go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageTerminalMiss {
    /// No attempt of the stage opened a tab yet.
    NotStarted,
    /// The app runs the stage itself: no agent ever gets a tab for it.
    AppRun,
    /// Its newest tab was closed (or its member is gone).
    Closed,
}

impl StageTerminalMiss {
    /// The note a double-click on `stage` shows instead.
    pub(crate) fn note(self, stage: &str) -> String {
        match self {
            Self::NotStarted => format!("The {stage} stage hasn't started."),
            Self::AppRun => format!("The {stage} stage is run by the app; it has no terminal."),
            Self::Closed => format!("The {stage} stage's terminal is closed."),
        }
    }
}

/// Where a double-click on `stage`'s box in `run`'s graph goes: the tab of
/// the stage's newest attempt that opened one, in pane set `member_key`
/// (the member the run started on; `None` when it is gone). `tab_open`
/// says whether a tab is still in a pane set. The newest tab decides: when
/// it is closed, an older attempt's that is still open is not gone to. A
/// stage with no tab that the app runs itself in `bp` (the run's workflow,
/// when it reads) never gets one.
pub(crate) fn stage_terminal(
    run: &Run,
    bp: Option<&Blueprint>,
    stage: &str,
    member_key: Option<&str>,
    tab_open: impl Fn(&str, u64) -> bool,
) -> Result<StageTerminal, StageTerminalMiss> {
    let tab_id = run
        .attempts
        .iter()
        .rev()
        .filter(|a| a.stage == stage)
        .find_map(|a| a.tab_id)
        .ok_or_else(|| {
            let app_run = bp.is_some_and(|bp| bp.stage(stage).is_some_and(|st| bp.is_foreman(st)));
            if app_run {
                StageTerminalMiss::AppRun
            } else {
                StageTerminalMiss::NotStarted
            }
        })?;
    let key = member_key.ok_or(StageTerminalMiss::Closed)?;
    let (task_id, worktree_id) =
        a2a_broker::parse_task_member_pane_key(key).ok_or(StageTerminalMiss::Closed)?;
    if !tab_open(key, tab_id) {
        return Err(StageTerminalMiss::Closed);
    }
    Ok(StageTerminal {
        task_id: task_id.to_string(),
        worktree_id: worktree_id.to_string(),
        tab_id,
    })
}

/// The run-scoped part of the Factory page: one run's header, graph and
/// stage record, with what was chosen and typed there. Held once by the
/// page ([`FactoryView::pane`]) and once per task Factory tab.
pub(crate) struct RunPane {
    /// The run shown, by id.
    pub chosen: Option<String>,
    /// The stage whose record is open under the graph.
    pub open_stage: Option<String>,
    /// The selected tab of attempts (by index into the run's attempts),
    /// with the formatted text its panel shows: at most one per attempt.
    /// Reset to the defaults ([`default_tab`]) when another run or stage is
    /// chosen.
    pub expanded: HashMap<usize, (Expand, Entity<markdown::Markdown>)>,
    /// The run and stage whose attempts' tabs were last reset, so they are
    /// reset once per choice.
    pub(super) tabs_for: Option<(String, String)>,
    /// Since that reset, the newest attempt was given its default tab, or a
    /// tab was picked or closed by hand: no default is given again, so a
    /// tab closed stays closed.
    pub(super) tabs_defaulted: bool,
    /// Attempts (by index) opened or collapsed by hand since the run or
    /// stage was chosen; any other follows [`attempt_open`]'s default.
    pub(super) attempts_toggled: HashMap<usize, bool>,
    /// The feedback box for a stage awaiting approval. `None` until made
    /// with a window ([`RunPane::make_boxes`]); the page makes its own as
    /// it opens.
    pub feedback: Option<Entity<Editor>>,
    /// The answer box for an agent's question; made with `feedback`.
    pub answer: Option<Entity<Editor>>,
    /// The text the feedback and answer boxes start with when they are
    /// made: a draft restored before they were.
    box_seeds: (String, String),
    /// The chosen run's workflow.
    pub(super) drawn: Option<DrawnWorkflow>,
    /// The chosen run's graph layout, laid out again only when its run,
    /// workflow, attempts or reruns change (see [`graph_layout`](crate::workspace::factory_load::graph_layout)).
    pub(super) graph_layout: std::cell::RefCell<Memo<GraphKey, ::factory::Layout>>,
    /// What to review before approving the chosen run, while it waits.
    pub(super) review: Option<ReviewView>,
    /// The answers to its open questions, while it waits with some.
    pub(super) answers: Option<ReviewAnswers>,
    /// What the chosen run's latest verify found, for its stage's record.
    pub(super) verify: Option<super::factory_record::VerifyRecord>,
    /// The chosen run's kept answers (by its id), for the answers to start
    /// from when they are next made.
    restored_answers: Option<(String, AnswersDraft)>,
    /// The chosen run's whole request shows in its header, not just its
    /// start.
    pub(super) request_expanded: bool,
    /// A Done result's grid rows' formatted values, by attempt (index into
    /// the run's attempts) and output name, made as they are first drawn.
    /// Emptied when another run is chosen.
    pub(super) result_values: std::cell::RefCell<HashMap<(usize, String), Entity<markdown::Markdown>>>,
    /// The grid rows cut at three lines that show whole (**Show all**), by
    /// attempt and output name. Emptied when another run or stage is
    /// chosen.
    pub(super) result_open: HashSet<(usize, String)>,
    /// The height a box cut to a few lines (a grid row's value, the
    /// request's one line) would take whole, by key, as the last frame
    /// laid it out ([`super::factory_record::measure_child`]): whether it
    /// is cut, and gets a **Show all**. Emptied when another run is chosen.
    pub(super) cut_heights: std::rc::Rc<std::cell::RefCell<HashMap<gpui::SharedString, f32>>>,
    /// The graph shows the routes that skip columns and that the run never
    /// took (**Show skip routes**). For as long as the pane is kept.
    pub(super) show_skip_routes: bool,
    /// The graph's sideways scroll: a long workflow is wider than the pane.
    pub(super) graph_scroll: gpui::ScrollHandle,
    /// The scroll of each scroll box in the run's header, record and footer
    /// (a tab's panel, a review value, the request, a question), by its
    /// element id: kept across frames so a box stays where it was scrolled
    /// to as the run ticks, and read to keep the wheel to a box while it can
    /// still move ([`super::factory_record::contain_scroll`]). With each, whether this
    /// frame drew it: one the last frame did not draw (a tab picked away
    /// from, a value gone) is dropped ([`Self::prune_scrolls`]). Emptied
    /// when another run is chosen.
    scrolls: std::cell::RefCell<HashMap<gpui::SharedString, (gpui::ScrollHandle, bool)>>,
    /// The record's scroll (under the header and graph), read for its
    /// visible height: a tab's panel stays shorter than it
    /// ([`super::factory_record::panel_max_h`]).
    pub(super) record_scroll: gpui::ScrollHandle,
    /// The scroll of the block above the record (the header, the skill
    /// card and the graph), which scrolls only on a pane too short for it,
    /// the record's least height and the footer.
    pub(super) top_scroll: gpui::ScrollHandle,
    /// The next frame scrolls the pipeline to the open stage (a run or a
    /// stage was just chosen, or the pane changed between Graph and List
    /// view): the graph to its box, or the List view's rail to its row,
    /// once the one drawn has been laid out.
    pub(super) stage_reveal: std::cell::Cell<bool>,
    /// The List view's rail of stages, which scrolls when they do not fit.
    pub(super) rail_scroll: gpui::ScrollHandle,
    /// The rail's rows' focus, by stage, made as they are first drawn: ↑
    /// and ↓ move it from row to row. Emptied when another run is chosen.
    pub(super) rail_focus: std::cell::RefCell<HashMap<String, FocusHandle>>,
    /// The `Graph | List` switch's segments' focus, by label, made as they
    /// are first drawn: Tab reaches the switch and Enter or Space picks a
    /// segment. Kept as the switch moves between the graph and the rail.
    pub(super) view_focus: std::cell::RefCell<HashMap<&'static str, FocusHandle>>,
    /// The view the pane drew last (Graph or List, after the narrow pane
    /// fallback): drawing the other one reveals the open stage in it.
    pub(super) shown_view: std::cell::Cell<Option<StageView>>,
    /// The run header's ⋯ menu is open.
    pub(super) menu_open: bool,
    /// Where the press on the ⋯ button that is being handled landed, so the
    /// open menu's outside-press handler leaves that press to the button.
    pub(super) menu_press: Option<gpui::Point<Pixels>>,
    /// The run whose **Mark as done** waits on its confirm, under the run
    /// header ([`MARK_DONE_QUESTION`]).
    pub(super) mark_done_asking: Option<String>,
    /// The chosen run's verification skill card's formatted skill, while
    /// it shows one ([`HarnessWorkspace::sync_skill_card`]).
    pub(super) skill_card: Option<SkillCardView>,
    /// A task Factory tab's: the run it was asked to show (the run bar's
    /// **Open in Factory**) before the board listed it, chosen once it
    /// does ([`settle_choice`]).
    wanted: Option<String>,
    /// A task Factory tab's: it shows its task's newest run, and moves to a
    /// newer one as it comes (a run started again, a split idea's next
    /// item), until a run is picked in its picker ([`follows_after`]).
    follow_newest: bool,
    /// A task Factory tab's own focus, made with the boxes: where the
    /// keyboard goes on the tab while nothing in it is focused.
    pub(crate) focus: Option<FocusHandle>,
}

pub(crate) struct FactoryView {
    /// The run shown on the right of the run list: its header, graph and
    /// stage record.
    pub pane: RunPane,
    /// The view's own focus: where the keyboard goes while it is open and
    /// nothing in it is focused, so keys never reach the hidden tab.
    focus: FocusHandle,
}

/// The graph's sideways scroll offset (`offset` now, ≤ 0) that shows a box
/// at `left`..`left + width` of a `content`-wide graph in a `pane`-wide
/// view, with [`GRAPH_PAD`] room beside it: unchanged when it shows already.
pub(super) fn reveal_offset(offset: f32, left: f32, width: f32, pane: f32, content: f32) -> f32 {
    let max = (content - pane).max(0.0);
    let shown = -offset;
    let to = if left - GRAPH_PAD < shown {
        left - GRAPH_PAD
    } else if left + width + GRAPH_PAD > shown + pane {
        left + width + GRAPH_PAD - pane
    } else {
        shown
    };
    -to.clamp(0.0, max)
}

/// The width a run's graph may take in a `viewport`-wide window: less the
/// sidebar (`sidebar`: its width, while open) and its splitter, the run list
/// (`list`: the Factory page has one, a task's Factory tab none), the tool
/// panel beside a task's tabs (`tool_panel`: its width with its splitter,
/// while shown) and the graph's own margin.
pub(super) fn graph_width(viewport: f32, sidebar: Option<f32>, list: bool, tool_panel: Option<f32>) -> f32 {
    let mut w = viewport;
    if let Some(sidebar) = sidebar {
        w -= sidebar + SPLITTER_W;
    }
    if list {
        // The list and its right border.
        w -= LIST_W + 1.0;
    }
    if let Some(tool_panel) = tool_panel {
        w -= tool_panel;
    }
    w - 2.0 * GRAPH_PAD
}

/// The width a task's Factory tab gives its run's graph in a
/// `window_w`-wide window ([`graph_width`] with no run list): the tab is a
/// center tab, not a page, so both rails are there (the left one always,
/// the tools rail whenever no page covers the center), with the sidebar and
/// the tool panel (`tool_panel`) while they show.
pub(super) fn task_tab_graph_width(window_w: f32, sidebar: Option<f32>, tool_panel: Option<f32>) -> f32 {
    use super::rail::{LEFT_RAIL_W, TOOL_RAIL_W};
    graph_width(window_w - LEFT_RAIL_W - TOOL_RAIL_W, sidebar, false, tool_panel)
}

/// After a board load, or as its Factory tab comes on screen, the run a
/// task's pane shows, from the task's `runs` (newest first, see
/// [`task_runs`]), the run it shows (`chosen`), the one it was asked to
/// show before the board listed it (`wanted`) and whether it follows the
/// newest (`follow`: see [`follows_after`]). Returns the run to choose
/// (`None`: leave it), and whether `wanted` is kept for a later load
/// (`more_coming`: a load is in flight). The wanted run once listed; the
/// chosen one while listed, unless the pane follows the newest (and no
/// wanted run is coming); else the newest.
pub(super) fn settle_choice(
    runs: &[&str],
    chosen: Option<&str>,
    wanted: Option<&str>,
    follow: bool,
    more_coming: bool,
) -> (Option<String>, bool) {
    let listed = |id: &str| runs.contains(&id);
    if let Some(wanted) = wanted.filter(|id| listed(id)) {
        return ((chosen != Some(wanted)).then(|| wanted.to_string()), false);
    }
    let keep_wanted = wanted.is_some() && more_coming;
    let newest = runs.first().copied();
    // While a run asked for is still coming, the run shown stays.
    if chosen.is_some_and(listed) && (keep_wanted || !follow || chosen == newest) {
        return (None, keep_wanted);
    }
    (newest.map(str::to_string), keep_wanted)
}

/// Who chose the run a task's Factory tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunChoice {
    /// A click in the tab's run picker.
    Picker,
    /// The run bar's **Open in Factory**, **Answer** or **Review**, or a
    /// run asked for that way landing on the board.
    Bar,
}

/// Whether a task's Factory tab follows its task's newest run (`newest`,
/// [`task_runs`]' first) after run `run_id` was chosen by `by`: a pick in
/// the picker sticks to its run for good; the run bar's choice follows
/// again when it names the newest run, and sticks to any other.
pub(super) fn follows_after(by: RunChoice, newest: Option<&str>, run_id: &str) -> bool {
    by == RunChoice::Bar && newest == Some(run_id)
}

impl RunPane {
    /// A pane with no run chosen and its boxes not made yet; made without a
    /// window, so a task's can be made anywhere.
    pub(crate) fn new() -> Self {
        Self {
            chosen: None,
            open_stage: None,
            expanded: HashMap::new(),
            tabs_for: None,
            tabs_defaulted: false,
            attempts_toggled: HashMap::new(),
            feedback: None,
            answer: None,
            box_seeds: (String::new(), String::new()),
            drawn: None,
            graph_layout: std::cell::RefCell::new(Memo::new(1)),
            review: None,
            answers: None,
            verify: None,
            restored_answers: None,
            request_expanded: false,
            result_values: std::cell::RefCell::new(HashMap::new()),
            result_open: HashSet::new(),
            cut_heights: std::rc::Rc::new(std::cell::RefCell::new(HashMap::new())),
            show_skip_routes: false,
            graph_scroll: gpui::ScrollHandle::new(),
            scrolls: std::cell::RefCell::new(HashMap::new()),
            record_scroll: gpui::ScrollHandle::new(),
            top_scroll: gpui::ScrollHandle::new(),
            stage_reveal: std::cell::Cell::new(true),
            rail_scroll: gpui::ScrollHandle::new(),
            rail_focus: std::cell::RefCell::new(HashMap::new()),
            view_focus: std::cell::RefCell::new(HashMap::new()),
            shown_view: std::cell::Cell::new(None),
            menu_open: false,
            menu_press: None,
            mark_done_asking: None,
            skill_card: None,
            wanted: None,
            follow_newest: true,
            focus: None,
        }
    }

    /// Make the feedback and answer boxes, when they are not made yet,
    /// starting with the text kept for them.
    pub(super) fn make_boxes(&mut self, window: &mut Window, cx: &mut App) {
        if self.focus.is_none() {
            self.focus = Some(cx.focus_handle());
        }
        if self.feedback.is_none() {
            let text = std::mem::take(&mut self.box_seeds.0);
            let lines = (2, super::factory_record::NOTE_MAX_LINES);
            self.feedback = Some(note_editor("What should change before you approve?", &text, lines, window, cx));
        }
        if self.answer.is_none() {
            let text = std::mem::take(&mut self.box_seeds.1);
            let lines = super::factory_record::ANSWER_LINES;
            self.answer = Some(note_editor("Your answer…", &text, lines, window, cx));
        }
    }

    /// The feedback box's text (what it will start with, until it is made).
    pub(super) fn feedback_text(&self, cx: &App) -> String {
        match &self.feedback {
            Some(editor) => editor.read(cx).text(cx),
            None => self.box_seeds.0.clone(),
        }
    }

    /// The answer box's text (what it will start with, until it is made).
    pub(super) fn answer_text(&self, cx: &App) -> String {
        match &self.answer {
            Some(editor) => editor.read(cx).text(cx),
            None => self.box_seeds.1.clone(),
        }
    }

    /// Whether **Send feedback** is enabled, and Enter in the feedback box
    /// sends: the box holds something besides white space.
    pub(super) fn feedback_sendable(&self, cx: &App) -> bool {
        has_text(&self.feedback_text(cx))
    }

    /// Whether **Send answer** is enabled, and Enter in the answer box
    /// sends: the box holds something besides white space.
    pub(super) fn answer_sendable(&self, cx: &App) -> bool {
        has_text(&self.answer_text(cx))
    }

    /// **Send answers** for run `run_id`'s open questions
    /// ([`send_answers_button`]): `None` while it is not shown, else
    /// whether it is enabled, and Enter in an "Other…" box sends.
    pub(super) fn send_answers_button(&self, run_id: &str, cx: &App) -> Option<bool> {
        let answers = self.answers.as_ref().filter(|a| a.run_id() == run_id);
        send_answers_button(
            answers.is_none_or(|a| a.matched(cx)),
            answers.is_some_and(|a| !a.review_answers(cx).is_empty()),
            self.feedback_sendable(cx),
        )
    }

    /// Make the feedback box's text `text` without a window.
    pub(super) fn set_feedback(&mut self, text: &str, cx: &mut App) {
        match &self.feedback {
            Some(editor) => set_editor_text(editor, text, cx),
            None => self.box_seeds.0 = text.to_string(),
        }
    }

    /// Make the answer box's text `text` without a window.
    pub(super) fn set_answer(&mut self, text: &str, cx: &mut App) {
        match &self.answer {
            Some(editor) => set_editor_text(editor, text, cx),
            None => self.box_seeds.1 = text.to_string(),
        }
    }

    /// Show run `run_id` (or none) with its current stage's record open.
    /// Moving to another run empties the feedback and answer boxes, so a
    /// draft typed for one run is never sent to another, then fills them
    /// from that run's kept `draft`.
    fn choose(
        &mut self,
        board: &[BoardEntry],
        run_id: Option<String>,
        draft: Option<RunDraft>,
        cx: &mut App,
    ) {
        if self.chosen != run_id {
            self.set_feedback("", cx);
            self.set_answer("", cx);
        }
        self.restored_answers = None;
        if let (Some(draft), Some(id)) = (draft, run_id.as_ref()) {
            self.set_feedback(&draft.feedback, cx);
            self.set_answer(&draft.answer, cx);
            self.restored_answers = draft.answers.map(|a| (id.clone(), a));
        }
        self.select_run(board, run_id);
    }

    /// [`Self::choose`] without the boxes: show run `run_id` (or none) with
    /// its current stage's record open, everything shown for the run before
    /// it reset.
    fn select_run(&mut self, board: &[BoardEntry], run_id: Option<String>) {
        self.open_stage = run_id
            .as_deref()
            .and_then(|id| board_entry(board, id))
            .map(|e| run_stage(&e.run))
            .filter(|stage| !stage.is_empty());
        self.chosen = run_id;
        self.expanded.clear();
        self.tabs_for = None;
        self.tabs_defaulted = false;
        self.attempts_toggled.clear();
        self.review = None;
        self.answers = None;
        self.verify = None;
        self.request_expanded = false;
        self.result_values.borrow_mut().clear();
        self.result_open.clear();
        self.cut_heights.borrow_mut().clear();
        self.menu_open = false;
        self.mark_done_asking = None;
        self.scrolls.borrow_mut().clear();
        self.rail_focus.borrow_mut().clear();
        self.stage_reveal.set(true);
    }

    /// The scroll of the scroll box with element id `id`
    /// ([`Self::scrolls`]), made the first time it is asked for, and marked
    /// drawn this frame.
    pub(super) fn scroll(&self, id: &gpui::SharedString) -> gpui::ScrollHandle {
        let mut scrolls = self.scrolls.borrow_mut();
        let (handle, drawn) = scrolls.entry(id.clone()).or_default();
        *drawn = true;
        handle.clone()
    }

    /// Before a frame draws the pane: drop the scrolls the last frame did
    /// not draw, and mark the rest undrawn for this one.
    pub(super) fn prune_scrolls(&self) {
        self.scrolls.borrow_mut().retain(|_, (_, drawn)| std::mem::take(drawn));
    }
}

/// What a run header's one line shows of `request` until **Show all**:
/// its lines, trimmed, without the blank ones, joined by spaces; the line
/// is cut with an ellipsis where the pane ends.
pub(super) fn request_line(request: &str) -> String {
    request
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a reply box's `text` can be sent: it holds something besides
/// white space.
pub(super) fn has_text(text: &str) -> bool {
    !text.trim().is_empty()
}

/// **Send answers** on a stage awaiting approval with open questions:
/// shown (`Some`) only while an answer is not the recommendation
/// (`matched` false), in place of Approve, and enabled while there is an
/// answer (`any_answer`) or a note in the feedback box (`note`) to send.
pub(super) fn send_answers_button(matched: bool, any_answer: bool, note: bool) -> Option<bool> {
    (!matched).then_some(any_answer || note)
}

/// Make `editor`'s text `text` without a window (its buffer's text is
/// replaced).
pub(super) fn set_editor_text(editor: &Entity<Editor>, text: &str, cx: &mut App) {
    if let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() {
        buffer.update(cx, |b, cx| {
            b.set_text(text, cx);
        });
    }
}

pub(super) fn board_entry<'a>(board: &'a [BoardEntry], run_id: &str) -> Option<&'a BoardEntry> {
    board.iter().find(|e| e.run.id == run_id)
}

/// Whether choosing `next` in a view showing `current` rebuilds the view's
/// state. Choosing the run already chosen leaves it, and its restored
/// answers, alone.
fn should_choose(current: Option<&str>, next: Option<&str>) -> bool {
    current != next
}

/// The run the list shows first: the top row of its first group.
fn first_listed(board: &[BoardEntry]) -> Option<String> {
    grouped(board)
        .first()
        .and_then(|(_, rows)| rows.first())
        .map(|row| row.entry.run.id.clone())
}

/// The conductor badge's words for a waiting run: its task, then its row line.
pub(crate) fn waiting_text(task: &str, line: &str) -> String {
    format!("{task}: {line}")
}

pub(super) fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Who works `stage` of `bp` on a task of `task_kind`: `app` for the
/// foreman, else the stage's agent, with its model and effort when the stage
/// sets them. Empty when the task is gone.
pub(super) fn worker_label(bp: &Blueprint, stage: &str, task_kind: Option<&AgentKind>) -> String {
    let st = bp.stage(stage);
    if st.is_some_and(|s| bp.is_foreman(s)) {
        return "app".to_string();
    }
    let Some(task_kind) = task_kind else {
        return String::new();
    };
    let mut label = agent_display(&stage_agent_named(bp, stage, task_kind));
    if let Some(model) = st.and_then(|s| s.model.as_deref()) {
        label.push_str(&format!(" · {model}"));
    }
    if let Some(effort) = st.and_then(|s| s.effort.as_deref()) {
        label.push_str(&format!(" · {effort} effort"));
    }
    label
}

/// The view's small buttons, in the run bar's look. A disabled one is
/// dimmed; the caller leaves its click out.
/// Why a factory run can't be started now, shown by the Factories list's
/// **New run** and the empty view's **Start a factory run**: a run works in
/// a project, so with none there is nothing to start (`None`: it can be).
pub(super) fn start_run_blocked(has_projects: bool) -> Option<&'static str> {
    (!has_projects).then_some("Add a project to start a factory run")
}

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
/// New Task dialog makes its brief but shorter (`lines`: from its first to
/// its second, then it scrolls), as it sits in the footer pinned under the
/// record, starting with `text`.
fn note_editor(placeholder: &str, text: &str, lines: (u32, u32), window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::auto_height(lines.0 as usize, lines.1 as usize, window, cx);
        e.set_placeholder_text(placeholder, window, cx);
        if !text.is_empty() {
            e.set_text(text, window, cx);
        }
        e
    })
}

impl ReviewView {
    pub(super) fn run_id(&self) -> &str {
        &self.run_id
    }
}

/// An open question's single-line box for an answer of one's own,
/// starting with `text`.
fn other_editor(text: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::single_line(window, cx);
        e.set_placeholder_text("Or write your own answer…", window, cx);
        if !text.is_empty() {
            e.set_text(text, window, cx);
        }
        e
    })
}

impl HarnessWorkspace {
    /// Open the Factory view, or bring it to `run_id` when it is open:
    /// choose `run_id` (else, on first opening, the first listed run) and
    /// open its current stage. A run already chosen keeps its open stage
    /// and selected tabs. `focus_answer` opens the current stage and puts
    /// the keyboard in its answer box, for an agent's question.
    pub(crate) fn open_factory_view(
        &mut self,
        run_id: Option<&str>,
        focus_answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The Workflows page and this view share the center.
        self.take_workflows_view();
        self.schedules_view = None;
        self.show_center_page_section();
        let opening = self.factory_view.is_none();
        // The task Factory tab on screen goes under the view: what was typed
        // in it is kept for its run, for the view to take up if it shows it.
        if opening && let Some(task_id) = self.factory_tab_seen.take() {
            self.park_task_pane(&task_id, cx);
        }
        // Read before anything chooses a run in the new view (the reload
        // below does), which would overwrite it.
        let last_chosen = self.factory_drafts.last_chosen.clone();
        if opening {
            let mut pane = RunPane::new();
            pane.make_boxes(window, cx);
            self.factory_view = Some(FactoryView {
                pane,
                focus: cx.focus_handle(),
            });
            self.ensure_factory_refresh(cx);
        }
        self.reload_factory_board(cx);
        let board = &self.factory_board;
        let named = run_id
            .filter(|id| board_entry(board, id).is_some())
            .map(str::to_string);
        // A run not on the board yet (one just started, its save still
        // being read): chosen once the load in flight lands.
        self.factory_wanted = run_id
            .filter(|_| named.is_none() && self.factory_load.loading())
            .map(str::to_string);
        let page = RunPaneKey::Page;
        let chosen = self.run_pane(&page).and_then(|p| p.chosen.clone());
        if let Some(id) = named {
            if chosen.as_deref() != Some(id.as_str()) {
                self.factory_choose(&page, Some(id), cx);
            }
        } else if opening {
            // Back where the view was left, else at the top of the list.
            let last = last_chosen.filter(|id| board_entry(board, id).is_some());
            let first = last.or_else(|| first_listed(board));
            self.factory_choose(&page, first, cx);
        }
        let board = &self.factory_board;
        let Some(view) = self.factory_view.as_mut() else {
            return;
        };
        if focus_answer {
            let pane = &mut view.pane;
            pane.open_stage = pane
                .chosen
                .as_deref()
                .and_then(|id| board_entry(board, id))
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            pane.stage_reveal.set(true);
            if let Some(answer) = &pane.answer {
                window.focus(&answer.focus_handle(cx), cx);
            }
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
            && view.pane.chosen.as_deref() == Some(run_id)
        {
            view.pane.open_stage = board_entry(board, run_id)
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            view.pane.stage_reveal.set(true);
            self.sync_factory_tabs(&RunPaneKey::Page, cx);
            cx.notify();
        }
    }

    /// Close the Factory view without moving anywhere (⌘W, or a tab
    /// shortcut); the keyboard goes back to the active pane. Nothing happens
    /// when it is not open.
    pub(crate) fn close_factory_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.take_factory_view(cx) {
            return;
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Drop the Factory view, keeping its chosen run's drafts on the
    /// workspace for when it opens again: the one way the view goes
    /// (`select` and [`Self::close_factory_view`]). `false` when it was not
    /// open.
    pub(crate) fn take_factory_view(&mut self, cx: &App) -> bool {
        if self.factory_view.is_none() {
            return false;
        }
        self.stash_factory_draft(&RunPaneKey::Page, cx);
        self.factory_view = None;
        self.factory_wanted = None;
        self.factory_note_seen(cx);
        true
    }

    /// The morning summary counts from the last time the Factory view was
    /// open: note now as that time, when the view is open (it closes, is
    /// replaced, or the app quits).
    pub(crate) fn factory_note_seen(&mut self, cx: &App) {
        self.prefs.factory_last_seen = Some(now_secs());
        self.save_prefs(cx);
    }

    /// Keep what run pane `key` holds for its chosen run (see
    /// [`FactoryDrafts`]).
    fn stash_factory_draft(&mut self, key: &RunPaneKey, cx: &App) {
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let Some(e) = pane
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
        else {
            return;
        };
        let answers = pane
            .answers
            .as_ref()
            .filter(|a| a.run_id == e.run.id)
            .map(|a| AnswersDraft {
                attempt: a.attempt,
                questions: a.questions.clone(),
                chosen: a.chosen.clone(),
                other: a
                    .other
                    .iter()
                    .enumerate()
                    .map(|(i, editor)| match editor {
                        Some(editor) => editor.read(cx).text(cx),
                        None => a.other_seed.get(i).cloned().unwrap_or_default(),
                    })
                    .collect(),
            })
            .filter(|a| !a.is_default());
        let draft = RunDraft {
            point: draft_point(&e.run),
            feedback: pane.feedback_text(cx),
            answer: pane.answer_text(cx),
            answers,
        };
        let run_id = e.run.id.clone();
        self.factory_drafts.put(&run_id, draft);
    }

    /// Choose run `run_id` (or none) in run pane `key`: what was typed for
    /// the run chosen until now is kept, and the new one's kept draft, if
    /// it is still current, fills its boxes. The page's choice is the one
    /// it comes back to when it opens again.
    fn factory_choose(&mut self, key: &RunPaneKey, run_id: Option<String>, cx: &mut App) {
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let changing = should_choose(pane.chosen.as_deref(), run_id.as_deref());
        if !changing {
            return;
        }
        self.stash_factory_draft(key, cx);
        let draft = run_id
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
            .and_then(|e| self.factory_drafts.take(&e.run));
        let page = self.factory_view.as_mut().map(|v| &mut v.pane);
        let Some(pane) = pane_mut(page, &mut self.task_run_panes, key) else {
            return;
        };
        pane.choose(&self.factory_board, run_id, draft, cx);
        if *key == RunPaneKey::Page {
            self.factory_drafts.last_chosen = pane.chosen.clone();
        }
    }

    /// Run `run_id`'s draft was sent or acted on: nothing of it is kept.
    pub(super) fn factory_draft_taken(&mut self, run_id: &str) {
        self.factory_drafts.drop_run(run_id);
    }

    /// Re-read the board from disk and repaint.
    pub(crate) fn refresh_factory_board(&mut self, cx: &mut Context<Self>) {
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// [`Self::refresh_factory_board`] without the repaint, for callers that
    /// notify themselves: once the workspace is built, after every save of a
    /// run, and on opening the view. The board is read off the UI thread and
    /// lands, repainting, in [`Self::factory_board_loaded`]; a reload asked
    /// for while one is in flight is made once that one lands.
    pub(crate) fn reload_factory_board(&mut self, cx: &mut App) {
        self.factory.board_read_at = Some(std::time::Instant::now());
        if let LoadStart::Start(generation) = self.factory_load.request() {
            self.start_factory_board_load(generation, cx);
        }
    }

    /// Read the board (load `generation`) on a background thread, with the
    /// caches, and, while the view or a task's Factory tab is on screen,
    /// probe the leases of the runs this instance has not loaded.
    fn start_factory_board_load(&mut self, generation: u64, cx: &mut App) {
        let request = BoardRequest {
            tasks_root: self.data_dir.join("tasks"),
            tasks: self.task_store.tasks().to_vec(),
            snapshots: std::mem::take(&mut self.factory_snapshots),
            archived: std::mem::take(&mut self.factory_archived),
            probe: self.factory_refresh_wanted().then(|| self.factory_loaded_run_ids()),
            run_cwds: self.factory_loaded_run_cwds(),
            skills: Some(SkillRequest {
                store: skill_store(&self.data_dir),
                repo_roots: self
                    .data
                    .repos
                    .iter()
                    .map(|r| (r.name.clone(), r.repo_root.clone()))
                    .collect(),
                known: self.factory.skill_asks.clone(),
            }),
        };
        let ws = self.factory_handle.clone();
        cx.spawn(async move |cx| {
            let read = cx.background_spawn(async move { read_board(request) }).await;
            let _ = ws.update(cx, |ws, cx| ws.factory_board_loaded(generation, read, cx));
        })
        .detach();
    }

    /// Board load `generation` came back: its caches go back, and, unless it
    /// is older than the load in flight, it goes on screen. In an open view,
    /// with no run chosen (the board was empty) or the chosen one gone with
    /// its task (deleted), the first listed run is chosen; a chosen run
    /// merely missing from this read keeps its last known entry (see
    /// [`keep_chosen`]), archived if its task now is. The same for the task
    /// Factory tab on screen, which settles on its task's newest run
    /// ([`settle_choice`]).
    fn factory_board_loaded(&mut self, generation: u64, read: BoardRead, cx: &mut Context<Self>) {
        let BoardRead {
            entries,
            locked_elsewhere,
            snapshots,
            mut archived,
            skill_asks,
        } = read;
        let done = self.factory_load.finished(generation, &mut archived);
        self.factory_snapshots = snapshots;
        self.factory_archived = archived;
        let LoadDone::Apply { rerun } = done else {
            return;
        };
        // The skills each run asks to approve, but those approved here since
        // this read began. With no read left in flight, every later read
        // began after those approvals, so they need no filtering any more
        // (and a skill changed back to one approved earlier asks again).
        if let Some(mut asks) = skill_asks {
            let approved = &self.factory.skills_approved;
            asks.retain(|_, a| {
                !approved.contains(&(a.key.clone(), a.review.source.clone(), a.review.fingerprint.clone()))
            });
            self.factory.skill_asks = asks;
            if rerun.is_none() {
                self.factory.skills_approved.clear();
            }
        }
        let chosen = self.run_pane(&RunPaneKey::Page).and_then(|p| p.chosen.clone());
        let last = chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
            .cloned();
        // The run of the task Factory tab on screen, and its last entry.
        let tab = self.factory_tab_seen.clone();
        let tab_chosen = tab
            .as_ref()
            .and_then(|t| self.task_run_panes.get(t))
            .and_then(|p| p.chosen.clone());
        let tab_last = tab_chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
            .cloned();
        self.factory_board = entries;
        // The chosen runs when they are missing from this read and kept from
        // the last: they were not probed, so they keep what the last probe
        // found.
        let unprobed: Vec<String> = chosen
            .iter()
            .chain(tab_chosen.iter())
            .filter(|id| board_entry(&self.factory_board, id).is_none())
            .cloned()
            .collect();
        // The tab's run merely missing from this read stays, as the page's
        // does; one whose task is gone gives way to the task's newest below.
        if let Some(tab_last) = tab_last {
            keep_chosen(&mut self.factory_board, tab_last, self.task_store.tasks());
        }
        if self.factory_view.is_some() {
            let keep = match (chosen.as_deref(), last) {
                (None, _) => false,
                (Some(_), Some(last)) => {
                    keep_chosen(&mut self.factory_board, last, self.task_store.tasks())
                }
                (Some(id), None) => board_entry(&self.factory_board, id).is_some(),
            };
            if !keep {
                self.factory_choose(&RunPaneKey::Page, first_listed(&self.factory_board), cx);
            }
        }
        self.factory_summary.get_mut().clear();
        // A run this instance loaded since the probe answers from its own
        // lease instead.
        match locked_elsewhere {
            Some(mut locked) => {
                for id in unprobed {
                    if self.factory_locked_elsewhere.contains(&id) {
                        locked.insert(id);
                    }
                }
                self.factory_locked_elsewhere = locked
                    .into_iter()
                    .filter(|id| !self.factory_run_loaded(id))
                    .collect();
            }
            // Nothing on screen reads it: a page or tab shown later does not
            // start on what an old probe found.
            None if !self.factory_refresh_wanted() => self.factory_locked_elsewhere.clear(),
            None => {}
        }
        if let Some(id) = self.factory_wanted.take() {
            if self.factory_view.is_some() && board_entry(&self.factory_board, &id).is_some() {
                self.factory_choose(&RunPaneKey::Page, Some(id), cx);
            } else if rerun.is_some() {
                self.factory_wanted = Some(id);
            }
        }
        // A task the other build ended loses its Factory tab's run pane; a
        // live task pane whose run this read lists first gets the tab.
        self.ensure_factory_tabs(cx);
        if let Some(task_id) = &tab {
            self.settle_task_pane(task_id, rerun.is_some(), cx);
        }
        self.sync_factory_view(None, cx);
        cx.notify();
        if let Some(generation) = rerun {
            self.start_factory_board_load(generation, cx);
        }
    }

    /// Bring the run panes' reads of the disk up to date (see
    /// [`Self::sync_run_pane`]): the open page's and the task Factory tab's
    /// on screen. A tab off screen is brought up to date as it comes on
    /// ([`Self::sync_factory_tab_shown`]).
    fn sync_factory_view(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        for key in self.run_pane_keys() {
            self.sync_run_pane(&key, window.as_deref_mut(), cx);
        }
    }

    /// The keys of the run panes on screen: the page's while it is open,
    /// else the task Factory tab's that is.
    fn run_pane_keys(&self) -> Vec<RunPaneKey> {
        self.factory_view
            .is_some()
            .then_some(RunPaneKey::Page)
            .into_iter()
            .chain(
                self.factory_tab_seen
                    .clone()
                    .filter(|t| self.task_run_panes.contains_key(t))
                    .map(RunPaneKey::Task),
            )
            .collect()
    }

    /// Run pane `key`, when it is there: the page's while it is open, or a
    /// task Factory tab's.
    pub(crate) fn run_pane(&self, key: &RunPaneKey) -> Option<&RunPane> {
        match key {
            RunPaneKey::Page => self.factory_view.as_ref().map(|v| &v.pane),
            RunPaneKey::Task(task_id) => self.task_run_panes.get(task_id),
        }
    }

    /// [`Self::run_pane`], to change it.
    pub(crate) fn run_pane_mut(&mut self, key: &RunPaneKey) -> Option<&mut RunPane> {
        let page = self.factory_view.as_mut().map(|v| &mut v.pane);
        pane_mut(page, &mut self.task_run_panes, key)
    }

    /// Bring run pane `key`'s reads of the disk up to date: for its chosen
    /// run, the workflow its graph is drawn from (its own, loaded or saved,
    /// else the app's current one) and which of its attempts kept their
    /// prompt. Its feedback and answer boxes are made with `window`, else
    /// once there is one.
    fn sync_run_pane(&mut self, key: &RunPaneKey, mut window: Option<&mut Window>, cx: &mut App) {
        let Some(pane) = self.run_pane_mut(key) else {
            return;
        };
        if pane.feedback.is_none() || pane.answer.is_none() {
            match window.as_deref_mut() {
                Some(window) => pane.make_boxes(window, cx),
                None => defer_factory_sync(cx),
            }
        }
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let Some(e) = pane
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
        else {
            if let Some(pane) = self.run_pane_mut(key) {
                pane.drawn = None;
                pane.review = None;
                pane.answers = None;
                pane.verify = None;
                pane.skill_card = None;
                pane.menu_open = false;
            }
            return;
        };
        // The run header's ⋯ menu closes once it has nothing to offer (the
        // run moved on, or another instance took it), so it never comes back
        // open with the button.
        // A split idea's header has the menu too (see
        // `render_factory_run_controls`).
        let moved_on_here = e.newest || !idea_items(&self.factory_board, e).is_empty();
        let acts = moved_on_here && !e.archived && self.factory_acts_here(&e.run.id);
        let menu_shown = menu_offered(&e.run, acts);
        // Mark as done's confirm goes once the run no longer offers it.
        let asking_kept = acts && mark_done_offered(&e.run, idea_items(&self.factory_board, e).len());
        let stale = pane
            .drawn
            .as_ref()
            .is_none_or(|d| d.run_id != e.run.id || d.source != WorkflowSource::Own);
        let drawn = stale.then(|| {
            let current = || workflow_named(&self.factory.workflows, &e.run.blueprint).clone();
            let (source, blueprint) = match self.factory_run_blueprint(&e.run.id) {
                Some(bp) => (WorkflowSource::Own, bp.clone()),
                None => match &e.workflow {
                    EntryWorkflow::Own(bp) => (WorkflowSource::Own, Blueprint::clone(bp)),
                    EntryWorkflow::Missing => (WorkflowSource::Current, current()),
                    EntryWorkflow::Unreadable => (WorkflowSource::Unreadable, current()),
                },
            };
            DrawnWorkflow {
                run_id: e.run.id.clone(),
                source,
                blueprint,
            }
        });
        // An archived task's run is never reviewed: it offers no action.
        let brief = drawn
            .as_ref()
            .map(|d| &d.blueprint)
            .or(pane.drawn.as_ref().map(|d| &d.blueprint))
            .filter(|_| !e.archived)
            .and_then(|bp| review_brief(bp, &e.run, &e.brief_files));
        let run_id = e.run.id.clone();
        let attempt = e.run.attempts.len().saturating_sub(1);
        let page = self.factory_view.as_mut().map(|v| &mut v.pane);
        if let Some(pane) = pane_mut(page, &mut self.task_run_panes, key) {
            if drawn.is_some() {
                pane.drawn = drawn;
            }
            pane.menu_open &= menu_shown;
            if !asking_kept || pane.mark_done_asking.as_deref() != Some(e.run.id.as_str()) {
                pane.mark_done_asking = None;
            }
        }
        self.sync_review(key, run_id, attempt, brief, window, cx);
        self.sync_factory_tabs(key, cx);
        self.sync_verify_record(key, cx);
        self.sync_skill_card(key, cx);
    }

    /// Make run pane `key`'s chosen run's cached review brief `brief`,
    /// keeping each value's formatted text (and any selection in it) and
    /// setting it only when the value changed; and keep the answers to its
    /// open questions while they are for the same `attempt` and questions.
    fn sync_review(
        &mut self,
        key: &RunPaneKey,
        run_id: String,
        attempt: usize,
        brief: Option<ReviewBrief>,
        mut window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let Some(pane) = self.run_pane_mut(key) else {
            return;
        };
        let Some(brief) = brief else {
            pane.review = None;
            pane.answers = None;
            return;
        };
        let old = pane.review.take().filter(|r| r.run_id == run_id);
        let mut values = Vec::with_capacity(brief.items.len());
        for (i, item) in brief.items.iter().enumerate() {
            let Some(text) = &item.markdown else {
                values.push(None);
                continue;
            };
            let kept = old
                .as_ref()
                .and_then(|r| r.values.get(i))
                .cloned()
                .flatten()
                .filter(|_| old.as_ref().is_some_and(|r| r.brief.items[i].name == item.name));
            values.push(Some(match kept {
                Some(markdown) => {
                    refresh_markdown(&markdown, text, cx);
                    markdown
                }
                None => new_markdown(text, cx),
            }));
        }
        let mut missing = false;
        pane.answers = match brief.questions.as_ref().filter(|q| !q.is_empty()) {
            None => None,
            Some(questions) => {
                let kept = pane.answers.take().filter(|a| {
                    a.run_id == run_id && a.attempt == attempt && a.questions == *questions
                });
                let mut answers = kept.unwrap_or_else(|| {
                    // The answers kept from when the view was last left,
                    // while they are for these questions.
                    let restored = pane
                        .restored_answers
                        .take()
                        .filter(|(id, d)| {
                            *id == run_id && d.attempt == attempt && d.questions == *questions
                        })
                        .map(|(_, d)| d);
                    let (chosen, other_seed) = match restored {
                        Some(d) => (d.chosen, d.other),
                        None => (
                            questions.iter().map(|q| q.recommended.clone()).collect(),
                            vec![String::new(); questions.len()],
                        ),
                    };
                    ReviewAnswers {
                        run_id: run_id.clone(),
                        attempt,
                        questions: questions.clone(),
                        chosen,
                        other: vec![None; questions.len()],
                        other_seed,
                    }
                });
                for (i, slot) in answers.other.iter_mut().enumerate() {
                    if slot.is_none() {
                        let seed = answers.other_seed.get(i).map_or("", String::as_str);
                        *slot = window.as_deref_mut().map(|w| other_editor(seed, w, cx));
                    }
                }
                missing |= answers.other.iter().any(Option::is_none);
                Some(answers)
            }
        };
        pane.review = Some(ReviewView {
            run_id,
            brief,
            values,
        });
        if missing {
            defer_factory_sync(cx);
        }
    }

    /// Show run `run_id` in run pane `key` (the page's: on the right of the
    /// list).
    pub(crate) fn choose_factory_run(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .run_pane(key)
            .is_some_and(|p| p.chosen.as_deref() != Some(run_id))
        {
            match key {
                RunPaneKey::Page => self.factory_wanted = None,
                // A choice here is the picker's (the run bar's goes through
                // `activate_factory_tab`, which sets it again after).
                RunPaneKey::Task(task_id) => {
                    let newest = task_runs(&self.factory_board, task_id)
                        .first()
                        .map(|e| e.run.id.clone());
                    let follow = follows_after(RunChoice::Picker, newest.as_deref(), run_id);
                    if let Some(pane) = self.run_pane_mut(key) {
                        pane.wanted = None;
                        pane.follow_newest = follow;
                    }
                }
            }
            self.factory_choose(key, Some(run_id.to_string()), cx);
            self.sync_run_pane(key, Some(window), cx);
            cx.notify();
        }
    }

    /// Open `stage`'s record under run pane `key`'s graph, its attempts'
    /// tabs at their defaults when it was not open already.
    pub(super) fn open_factory_stage(&mut self, key: &RunPaneKey, stage: &str, cx: &mut Context<Self>) {
        if let Some(pane) = self.run_pane_mut(key) {
            pane.open_stage = Some(stage.to_string());
            pane.stage_reveal.set(true);
            self.sync_factory_tabs(key, cx);
            cx.notify();
        }
    }

    /// Double-click on `stage`'s box in run pane `key`'s graph: select the
    /// member the run works in (leaving the Factory page) and bring the tab
    /// of the stage's newest attempt to the front. When it has none, or it
    /// was closed, a note says so and nothing else changes.
    pub(super) fn open_factory_stage_terminal(
        &mut self,
        key: &RunPaneKey,
        stage: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(e) = self
            .run_pane(key)
            .and_then(|p| p.chosen.as_deref())
            .and_then(|id| board_entry(&self.factory_board, id))
        else {
            return;
        };
        let member_key = self.factory_run_member_key(&e.run.id, &e.task_id);
        let bp = self.factory_entry_blueprint(e);
        let found = stage_terminal(&e.run, bp, stage, member_key.as_deref(), |k, t| {
            self.factory_tab_open(k, t)
        });
        // A stale member resolves to the home member or the coordinator, so
        // the selection must land on exactly the run's member.
        let found = found.and_then(|t| {
            let sel = Selection::Task {
                task_id: t.task_id.clone(),
                member_id: Some(t.worktree_id.clone()),
            };
            self.resolve_selection(&sel)
                .filter(|r| Some(&r.key) == member_key.as_ref())
                .map(|_| (sel, t.tab_id))
                .ok_or(StageTerminalMiss::Closed)
        });
        let (sel, tab_id) = match found {
            Ok(found) => found,
            Err(miss) => {
                self.set_note(miss.note(stage));
                cx.notify();
                return;
            }
        };
        self.select(sel, window, cx);
        let shown = self
            .resolve()
            .and_then(|r| self.panes.get(&r.key))
            .is_some_and(|p| p.tabs.iter().any(|t| t.id == tab_id));
        if shown {
            self.activate_tab(tab_id, window, cx);
        } else {
            self.set_note(StageTerminalMiss::Closed.note(stage));
            cx.notify();
        }
    }

    /// Whether the run shown by the open Factory view, or by the task
    /// Factory tab on screen, has a stage running, so its box breathes and
    /// the indicator ticker must keep repainting.
    pub(crate) fn factory_run_running(&self) -> bool {
        let tab = self.factory_tab_seen.clone().map(RunPaneKey::Task);
        [Some(RunPaneKey::Page), tab].into_iter().flatten().any(|key| {
            self.run_pane(&key)
                .and_then(|p| p.chosen.as_deref())
                .and_then(|id| board_entry(&self.factory_board, id))
                .is_some_and(|e| matches!(e.run.state, RunState::Running { .. }))
        })
    }

    /// Task `task_id`'s runs on the board, newest first (see
    /// [`task_runs`]): what its Factory tab's run picker lists.
    pub(crate) fn task_runs(&self, task_id: &str) -> Vec<&BoardEntry> {
        task_runs(&self.factory_board, task_id)
    }

    /// The task whose Factory tab is on screen: the active tab of the
    /// selected pane set, with no page over the center and the center not
    /// hidden by a maximized tool panel.
    pub(crate) fn shown_factory_task(&self) -> Option<String> {
        if self.center_covered() || (self.prefs.diff_open && self.tools_maximized) {
            return None;
        }
        let r = self.resolve()?;
        let task_id = r.task_id?;
        self.panes
            .get(&r.key)?
            .active_tab()
            .filter(|t| matches!(t.content, TabContent::Factory))?;
        Some(task_id)
    }

    /// Whether the board refreshes ([`BOARD_REFRESH`]) and probes leases:
    /// while the Factory page or a task's Factory tab is on screen.
    pub(crate) fn factory_refresh_wanted(&self) -> bool {
        self.factory_view.is_some() || self.shown_factory_task().is_some()
    }

    /// Run the board's refresh loop exactly while it is wanted
    /// ([`Self::factory_refresh_wanted`]): one loop, shared by the page and
    /// the tabs, started when one comes on screen and dropped (so stopped)
    /// once neither is. Asked on every frame and as the page opens.
    pub(crate) fn ensure_factory_refresh(&mut self, cx: &mut Context<Self>) {
        let wanted = self.factory_refresh_wanted();
        if !wanted {
            self.factory_refresh = None;
            return;
        }
        if self.factory_refresh.is_some() {
            return;
        }
        self.factory_refresh = Some(cx.spawn(async move |ws, cx| {
            loop {
                cx.background_executor().timer(BOARD_REFRESH).await;
                let gone = ws
                    .update(cx, |ws, cx| {
                        // Between a page closing and the next frame.
                        if ws.factory_refresh_wanted() {
                            ws.refresh_factory_board(cx);
                        }
                    })
                    .is_err();
                if gone {
                    break;
                }
            }
        }));
    }

    /// Each frame, before the center is drawn: follow which task's Factory
    /// tab is on screen. One that goes off screen keeps what was typed in
    /// it with its run's drafts ([`Self::park_task_pane`]); one that comes
    /// on takes it back, settles on a run when it has none, makes its boxes
    /// (with this window) and reads its run, and the board is read again,
    /// probing leases, so it never offers controls on a run another
    /// instance holds. The refresh loop runs while it, or the page, shows.
    pub(crate) fn sync_factory_tab_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_factory_task();
        if shown != self.factory_tab_seen {
            if let Some(old) = self.factory_tab_seen.take() {
                self.park_task_pane(&old, cx);
            }
            self.factory_tab_seen = shown.clone();
            if let Some(task_id) = shown {
                // A tab without its run pane (the pane was dropped while the
                // tab stayed): made again while the task has a run.
                self.ensure_factory_tab(&task_id, cx);
                let key = RunPaneKey::Task(task_id.clone());
                let unsettled = self
                    .run_pane(&key)
                    .is_some_and(|p| p.chosen.is_none() || p.wanted.is_some());
                if unsettled {
                    let loading = self.factory_load.loading();
                    self.settle_task_pane(&task_id, loading, cx);
                }
                self.unpark_task_pane(&task_id, cx);
                self.sync_run_pane(&key, Some(window), cx);
                self.reload_factory_board(cx);
            }
        }
        self.ensure_factory_refresh(cx);
    }

    /// Task `task_id`'s Factory tab went off screen: what was typed in its
    /// pane is kept with its run's drafts ([`FactoryDrafts`]) and its boxes
    /// emptied, so whichever pane shows the run next, the page or the tab,
    /// takes it up. One draft per run, shared by design: only the pane on
    /// screen holds typed text.
    fn park_task_pane(&mut self, task_id: &str, cx: &mut App) {
        let key = RunPaneKey::Task(task_id.to_string());
        self.stash_factory_draft(&key, cx);
        if let Some(pane) = self.run_pane_mut(&key) {
            pane.set_feedback("", cx);
            pane.set_answer("", cx);
            pane.answers = None;
        }
    }

    /// Task `task_id`'s Factory tab came on screen: its run's kept draft,
    /// while it is current, fills its boxes and answers again, its stage
    /// and tabs left as they were.
    fn unpark_task_pane(&mut self, task_id: &str, cx: &mut App) {
        let key = RunPaneKey::Task(task_id.to_string());
        let Some(run_id) = self.run_pane(&key).and_then(|p| p.chosen.clone()) else {
            return;
        };
        let Some(draft) = board_entry(&self.factory_board, &run_id)
            .and_then(|e| self.factory_drafts.take(&e.run))
        else {
            return;
        };
        if let Some(pane) = self.run_pane_mut(&key) {
            pane.set_feedback(&draft.feedback, cx);
            pane.set_answer(&draft.answer, cx);
            if let Some(answers) = draft.answers {
                pane.answers = None;
                pane.restored_answers = Some((run_id, answers));
            }
        }
    }

    /// Choose the run task `task_id`'s pane shows by [`settle_choice`]: the
    /// run it was asked for once listed, else its run while listed, else
    /// the task's newest. `more_coming`: a load is in flight, so an asked-for
    /// run not listed yet is still waited for.
    fn settle_task_pane(&mut self, task_id: &str, more_coming: bool, cx: &mut App) {
        let Some(pane) = self.task_run_panes.get(task_id) else {
            return;
        };
        let (pick, keep_wanted, landed) = {
            let runs: Vec<&str> = task_runs(&self.factory_board, task_id)
                .iter()
                .map(|e| e.run.id.as_str())
                .collect();
            let (pick, keep_wanted) = settle_choice(
                &runs,
                pane.chosen.as_deref(),
                pane.wanted.as_deref(),
                pane.follow_newest,
                more_coming,
            );
            // The run bar's run landing: followed again when it is the
            // newest, as when the bar chose it at once.
            let landed = pane
                .wanted
                .as_deref()
                .filter(|id| runs.contains(id))
                .map(|id| follows_after(RunChoice::Bar, runs.first().copied(), id));
            (pick, keep_wanted, landed)
        };
        if let Some(pane) = self.task_run_panes.get_mut(task_id) {
            if let Some(follow) = landed {
                pane.follow_newest = follow;
            }
            if !keep_wanted {
                pane.wanted = None;
            }
        }
        if let Some(run_id) = pick {
            self.factory_choose(&RunPaneKey::Task(task_id.to_string()), Some(run_id), cx);
        }
    }

    /// Bring task `task_id`'s Factory tab on screen (the task selected, no
    /// page over it), on run `run_id` when given (once the board lists it,
    /// if it does not yet): the run bar's **Open in Factory**. With
    /// `focus_answer` (**Answer**), its current stage's record opens and the
    /// keyboard goes to its answer box. Nothing happens for a task with no
    /// Factory tab.
    pub(crate) fn activate_factory_tab(
        &mut self,
        task_id: &str,
        run_id: Option<&str>,
        focus_answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_center_page(window, cx);
        if self.resolve().and_then(|r| r.task_id).as_deref() != Some(task_id) {
            let task = Selection::Task {
                task_id: task_id.to_string(),
                member_id: None,
            };
            self.select(task, window, cx);
        }
        let Some(r) = self
            .resolve()
            .filter(|r| r.task_id.as_deref() == Some(task_id))
        else {
            return;
        };
        self.ensure_factory_tab(task_id, cx);
        let key = RunPaneKey::Task(task_id.to_string());
        if self.run_pane(&key).is_none() {
            return;
        }
        self.show_factory_tab(&r.key, window, cx);
        // On screen now: its draft back, its boxes made, its run read.
        self.sync_factory_tab_shown(window, cx);
        if let Some(id) = run_id {
            if board_entry(&self.factory_board, id).is_some() {
                self.choose_factory_run(&key, id, window, cx);
                let newest = task_runs(&self.factory_board, task_id)
                    .first()
                    .map(|e| e.run.id.clone());
                if let Some(pane) = self.run_pane_mut(&key) {
                    pane.follow_newest = follows_after(RunChoice::Bar, newest.as_deref(), id);
                }
            } else {
                // A run just started, its save still being read.
                if !self.factory_load.loading() {
                    self.reload_factory_board(cx);
                }
                if let Some(pane) = self.run_pane_mut(&key) {
                    pane.wanted = Some(id.to_string());
                }
            }
        }
        let board = &self.factory_board;
        let Some(pane) = pane_mut(None, &mut self.task_run_panes, &key) else {
            return;
        };
        if focus_answer {
            pane.open_stage = pane
                .chosen
                .as_deref()
                .and_then(|id| board_entry(board, id))
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            pane.stage_reveal.set(true);
            if let Some(answer) = &pane.answer {
                window.focus(&answer.focus_handle(cx), cx);
            }
            // The stage just opened starts with its attempts' default tabs.
            self.sync_factory_tabs(&key, cx);
        } else {
            // Its own focus, made with its boxes just now.
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    /// The run bar's **Review**: task `task_id`'s Factory tab on run
    /// `run_id` ([`Self::activate_factory_tab`]) with the record of the
    /// stage it waits at open, to answer its open questions there, as
    /// [`Self::open_factory_review`] does on the page.
    pub(crate) fn review_factory_tab(
        &mut self,
        task_id: &str,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_factory_tab(task_id, Some(run_id), false, window, cx);
        let key = RunPaneKey::Task(task_id.to_string());
        let board = &self.factory_board;
        if let Some(pane) = pane_mut(None, &mut self.task_run_panes, &key)
            && pane.chosen.as_deref() == Some(run_id)
        {
            pane.open_stage = board_entry(board, run_id)
                .map(|e| run_stage(&e.run))
                .filter(|stage| !stage.is_empty());
            pane.stage_reveal.set(true);
            self.sync_factory_tabs(&key, cx);
            cx.notify();
        }
    }

    /// Task `task_id`'s Factory tab: a run picker while the task has more
    /// than one run, then its run as the Factory page shows it on the right
    /// of its list: header, graph and the open stage's record.
    pub(crate) fn render_task_factory_tab(
        &self,
        task_id: &str,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = |text: &'static str| {
            div()
                .flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(hx.tx2)
                .child(text)
                .into_any_element()
        };
        let key = RunPaneKey::Task(task_id.to_string());
        let Some(pane) = self.run_pane(&key) else {
            return note("This task's factory run shows here.");
        };
        let runs = self.task_runs(task_id);
        // The board not read yet, or the task's runs gone.
        if runs.is_empty() {
            return note("This task's factory run shows here.");
        }
        let picker = (runs.len() > 1).then(|| self.render_task_run_picker(pane, &key, &runs, hx, cx));
        div()
            .id("task-factory-tab")
            .when_some(pane.focus.as_ref(), |d, focus| d.track_focus(focus))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(hx.bg0)
            .children(picker)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.render_factory_run(pane, &key, hx, window, cx)),
            )
            .into_any_element()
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

    /// The Factories figures (needs you, running, a one-line summary), from
    /// the board the view shows.
    pub(crate) fn factory_entry_summary(&self) -> crate::workspace::factory_board::FactorySummary {
        self.factory_summary
            .borrow_mut()
            .get(&self.factory_board, now_secs(), local_offset_secs())
    }

    /// The newest run waiting on you, as `(run_id, "<task>: <row line>")`, for
    /// the conductor's badge. `None` when nothing waits, or while the Factory
    /// view is open (the badge would point at what is already on screen).
    pub(crate) fn factory_waiting_summary(&self) -> Option<(String, String)> {
        if self.factory_view.is_some() {
            return None;
        }
        // An archived task's run left waiting is history, not work. The
        // run itself, an item too, not the row it is listed under.
        let e = newest_waiting(&self.factory_board)?;
        let line = row_line(self.factory_entry_blueprint(e), &e.run, now_secs());
        Some((e.run.id.clone(), waiting_text(&e.task_name, &line)))
    }

    /// Whether another openOrchestra instance drives run `run_id`: this one
    /// has it loaded without its lease, or found the lease taken when it
    /// last read the board.
    pub(super) fn factory_run_elsewhere(&self, run_id: &str) -> bool {
        if self.factory_run_loaded(run_id) {
            return !self.factory_run_held(run_id);
        }
        self.factory_locked_elsewhere.contains(run_id)
    }

    /// Whether this instance may act on run `run_id`: no other instance
    /// drives it (a run that is not loaded is loaded by the action).
    pub(super) fn factory_acts_here(&self, run_id: &str) -> bool {
        !self.factory_run_elsewhere(run_id)
    }

    /// Approve run `run_id` from run pane `key` (the page's for its list);
    /// approving the pane's chosen run empties its feedback box, whose draft
    /// the approval made moot.
    pub(super) fn factory_approve_from_view(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_approve(run_id, window, cx) {
            return;
        }
        self.factory_draft_taken(run_id);
        if let Some(pane) = self.run_pane_mut(key)
            && pane.chosen.as_deref() == Some(run_id)
        {
            pane.set_feedback("", cx);
        }
    }

    /// The one action `e`'s row and its current stage's record offer.
    pub(super) fn factory_row_action(&self, e: &BoardEntry) -> RowAction {
        row_action(
            self.factory_entry_blueprint(e),
            &e.run,
            self.factory_acts_here(&e.run.id),
            e.newest,
            e.archived,
        )
    }

    /// What `e`'s row offers in its right-click menu ([`row_mark_done`]).
    /// Cheap for every row but a failed one, as it runs per row per frame.
    pub(crate) fn factory_row_mark_done(&self, e: &BoardEntry) -> RowMarkDone {
        if !matches!(e.run.state, RunState::Failed { .. }) {
            return RowMarkDone::None;
        }
        let in_turn = match e.run.parent.as_deref() {
            None => true,
            Some(idea) => {
                let items: Vec<Run> = self
                    .factory_board
                    .iter()
                    .filter(|o| o.task_slug == e.task_slug && o.run.parent.as_deref() == Some(idea))
                    .map(|o| o.run.clone())
                    .collect();
                chain_allows_mark_done(&e.run, &items)
            }
        };
        row_mark_done(
            &e.run,
            idea_items(&self.factory_board, e).len(),
            in_turn,
            e.newest,
            e.archived,
            self.factory_run_elsewhere(&e.run.id),
        )
    }

    /// What task `task_id`'s tile shows beside its PR badge for PR number
    /// `pr`: `risk high` when the factory run that recorded that PR was
    /// rated high ([`tile_risk`]), else nothing.
    pub(super) fn factory_tile_risk(&self, task_id: &str, pr: u64) -> Option<&'static str> {
        tile_risk(
            self.factory_board
                .iter()
                .filter(|e| e.task_id == task_id)
                .map(|e| (&e.run, self.factory_entry_blueprint(e), e.verify_words.as_slice())),
            pr,
        )
    }

    /// The workflow board run `e` follows: the loaded run's own, else its
    /// saved snapshot, else (a run from before snapshots) the app's
    /// current one. `None` when its saved workflow could not be read.
    pub(crate) fn factory_entry_blueprint<'a>(&'a self, e: &'a BoardEntry) -> Option<&'a Blueprint> {
        if let Some(bp) = self.factory_run_blueprint(&e.run.id) {
            return Some(bp);
        }
        match &e.workflow {
            EntryWorkflow::Own(bp) => Some(bp),
            EntryWorkflow::Missing => {
                Some(workflow_named(&self.factory.workflows, &e.run.blueprint))
            }
            EntryWorkflow::Unreadable => None,
        }
    }

    /// The agent kind of task `task_id`, which its stages run on unless they
    /// name their own (see `stage_agent`).
    pub(super) fn factory_task_kind(&self, task_id: &str) -> Option<AgentKind> {
        self.task_store.get(task_id).map(|t| t.agent_kind.clone())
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
        // The list panel shows the run list while it is open on Factories.
        let own_list = !factory_list_in_panel(self.prefs.sidebar_open, self.prefs.rail_section);
        frame
            .when(own_list, |d| {
                d.child(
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
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .child(self.render_factory_run(&view.pane, &RunPaneKey::Page, hx, window, cx)),
            )
            .into_any_element()
    }

}

#[cfg(test)]
mod tests {

    #[test]
    fn a_factory_run_needs_a_project() {
        assert_eq!(super::start_run_blocked(true), None);
        assert_eq!(super::start_run_blocked(false), Some("Add a project to start a factory run"));
    }

    use super::*;
    use super::super::factory_run_render::{
        HeaderControls, StageFacts, header_controls, header_pill, pipeline_label, state_pill,
    };
    use crate::workspace::factory_board::group_of;

    #[test]
    fn the_open_stage_keeps_its_state_colour() {
        let green = gpui::rgba(0x22aa55ff);
        let fill = gpui::rgba(0x111111ff);
        let raised = gpui::rgba(0x222222ff);
        assert_eq!(open_stage_colors(true, green, fill, raised), (green, raised));
        assert_eq!(open_stage_colors(false, green, fill, raised), (green, fill));
    }

    #[test]
    fn a_scroll_box_keeps_its_scroll_while_it_is_drawn() {
        let pane = RunPane::new();
        let id = gpui::SharedString::from("factory-attempt-0-panel-7");
        let first = pane.scroll(&id);
        first.set_offset(gpui::point(px(0.0), px(-40.0)));
        pane.prune_scrolls();
        assert_eq!(pane.scroll(&id).offset(), first.offset(), "drawn last frame: kept");
    }

    #[test]
    fn a_scroll_box_no_longer_drawn_is_forgotten() {
        let pane = RunPane::new();
        let old = gpui::SharedString::from("factory-attempt-0-panel-7");
        pane.scroll(&old);
        pane.prune_scrolls();
        // The next frame draws another tab's panel instead.
        pane.scroll(&gpui::SharedString::from("factory-attempt-0-panel-8"));
        pane.prune_scrolls();
        let scrolls = pane.scrolls.borrow();
        assert!(!scrolls.contains_key(&old));
        assert_eq!(scrolls.len(), 1);
    }
    use std::collections::HashSet;

    #[test]
    fn the_graph_scrolls_just_enough_to_show_the_open_stage() {
        // A 1000-wide graph in a 400-wide pane, scrolled to the start.
        let at = |offset, left| reveal_offset(offset, left, 120.0, 400.0, 1000.0);
        // Shown already: it stays.
        assert_eq!(at(0.0, 100.0), 0.0);
        // Past the right edge: scrolled until its right side shows, with room.
        assert_eq!(at(0.0, 700.0), -(700.0 + 120.0 + GRAPH_PAD - 400.0));
        // Before the left edge: scrolled back to it, with room.
        assert_eq!(at(-600.0, 300.0), -(300.0 - GRAPH_PAD));
        // Never past either end.
        assert_eq!(at(-600.0, 5.0), 0.0);
        assert_eq!(at(0.0, 990.0), -600.0);
        // A graph that fits does not scroll.
        assert_eq!(reveal_offset(0.0, 300.0, 120.0, 400.0, 380.0), 0.0);
    }

    #[test]
    fn the_record_header_names_the_stage_agent_model_and_effort() {
        let ready = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let claude = AgentKind::ClaudeCode;
        assert_eq!(
            worker_label(&ready, "implement", Some(&claude)),
            "Claude Code"
        );
        assert_eq!(
            worker_label(&ready, "self_review", Some(&claude)),
            "Codex · high effort"
        );
        assert_eq!(worker_label(&ready, "create_pr", Some(&claude)), "app");
        assert_eq!(worker_label(&ready, "gone", Some(&claude)), "Claude Code");
        let mine = Blueprint::parse(
            "blueprint:\n  name: mine\n  start:\n    to: build\n  stages:\n    build:\n      worker: builder\n      agent: pi\n      model: m\n      effort: low\n      prompt: Build it.\n      to: end\n",
            &|_| Err(std::io::Error::other("no files")),
        )
        .unwrap();
        assert_eq!(
            worker_label(&mine, "build", Some(&claude)),
            "pi · m · low effort"
        );
        assert_eq!(worker_label(&ready, "implement", None), "");
    }

    #[test]
    fn choosing_the_chosen_run_keeps_its_restored_answers() {
        // Re-choosing the run already chosen (as opening the view does after
        // the board reload chose it) must not rebuild its answers.
        assert!(!should_choose(Some("a"), Some("a")));
        assert!(!should_choose(None, None));
        assert!(should_choose(Some("a"), Some("b")));
        assert!(should_choose(Some("a"), None));
        assert!(should_choose(None, Some("a")));
    }

    #[test]
    fn clicking_a_tab_selects_it_and_clicking_it_again_closes_it() {
        let (prompt, inputs, result) = (Expand::Prompt, Expand::Inputs, Expand::Result);
        assert_eq!(next_tab(None, result), Some(result));
        assert_eq!(next_tab(Some(result), result), None);
        assert_eq!(next_tab(Some(prompt), inputs), Some(inputs));
        assert_eq!(next_tab(Some(inputs), prompt), Some(prompt));
    }

    #[test]
    fn the_newest_attempt_is_open_and_a_hand_toggle_wins() {
        // Newest open, older closed, by default.
        assert!(attempt_open(2, 2, None));
        assert!(!attempt_open(1, 2, None));
        assert!(!attempt_open(0, 2, None));
        // A hand toggle wins both ways.
        assert!(attempt_open(0, 2, Some(true)));
        assert!(!attempt_open(2, 2, Some(false)));
        // A new newest opens; the one it replaces closes unless toggled.
        assert!(attempt_open(3, 3, None));
        assert!(!attempt_open(2, 3, None));
        assert!(attempt_open(2, 3, Some(true)));
    }

    #[test]
    fn the_newest_attempt_starts_on_its_result_else_its_kept_prompt() {
        assert_eq!(default_tab(true, true, true), Some(Expand::Result));
        assert_eq!(default_tab(true, true, false), Some(Expand::Result));
        assert_eq!(default_tab(true, false, true), Some(Expand::Prompt));
        assert_eq!(default_tab(true, false, false), None);
        // Older attempts start closed.
        assert_eq!(default_tab(false, true, true), None);
        assert_eq!(default_tab(false, false, true), None);
    }

    #[test]
    fn waiting_badge_text() {
        assert_eq!(
            waiting_text("ui-polish", "spec ready for approval"),
            "ui-polish: spec ready for approval"
        );
    }

    #[test]
    fn an_unreadable_workflow_says_so() {
        use WorkflowSource::*;
        assert_eq!(
            workflow_note(Unreadable, false),
            Some("this run's saved workflow could not be read")
        );
        assert_eq!(
            workflow_note(Unreadable, true),
            Some("this run's saved workflow could not be read")
        );
        assert_eq!(workflow_note(Current, false), Some("drawn from the current workflow"));
        assert_eq!(
            workflow_note(Own, true),
            Some("workflow saved when this run was reloaded")
        );
        assert_eq!(workflow_note(Own, false), None);
    }

    fn waiting(id: &str) -> Run {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start(id, "t", "x", &bp, Default::default(), "1");
        run.state = RunState::AwaitingApproval {
            stage: "triage".into(),
        };
        run
    }

    /// Run `run` on the board, as task `t`'s.
    fn on_board(run: Run, newest: bool) -> BoardEntry {
        BoardEntry {
            run,
            task_id: "t".into(),
            task_name: "T".into(),
            task_slug: "t".into(),
            repo: "r".into(),
            newest,
            archived: false,
            workflow: EntryWorkflow::Missing,
            kept_prompts: HashSet::new(),
            brief_files: HashMap::new(),
            verify_words: Vec::new(),
        }
    }

    #[test]
    fn page_and_task_panes_choose_independently() {
        // Task `t` has two runs; the page and the task's Factory tab each
        // choose one, through their keys.
        let mut implementing = waiting("new");
        implementing.state = running("implement");
        let board = vec![on_board(waiting("old"), false), on_board(implementing, true)];
        let (page_key, tab_key) = (RunPaneKey::Page, RunPaneKey::Task("t".into()));
        let mut page = RunPane::new();
        let mut tabs = HashMap::from([("t".to_string(), RunPane::new())]);
        pane_mut(Some(&mut page), &mut tabs, &page_key)
            .unwrap()
            .select_run(&board, Some("old".into()));
        pane_mut(Some(&mut page), &mut tabs, &tab_key)
            .unwrap()
            .select_run(&board, Some("new".into()));
        assert_eq!(page.chosen.as_deref(), Some("old"));
        assert_eq!(page.open_stage.as_deref(), Some("triage"));
        assert_eq!(tabs["t"].chosen.as_deref(), Some("new"));
        assert_eq!(tabs["t"].open_stage.as_deref(), Some("implement"));

        // What the page shows of its run stays while the tab chooses again.
        page.open_stage = Some("spec".into());
        page.menu_open = true;
        page.mark_done_asking = Some("old".into());
        page.attempts_toggled.insert(0, true);
        pane_mut(Some(&mut page), &mut tabs, &tab_key)
            .unwrap()
            .select_run(&board, Some("old".into()));
        assert_eq!(tabs["t"].chosen.as_deref(), Some("old"));
        assert_eq!(tabs["t"].open_stage.as_deref(), Some("triage"));
        assert_eq!(page.chosen.as_deref(), Some("old"));
        assert_eq!(page.open_stage.as_deref(), Some("spec"));
        assert!(page.menu_open);
        assert_eq!(page.mark_done_asking.as_deref(), Some("old"));
        assert_eq!(page.attempts_toggled.get(&0), Some(&true));

        // And the tab's while the page does.
        pane_mut(Some(&mut page), &mut tabs, &page_key)
            .unwrap()
            .select_run(&board, Some("new".into()));
        assert_eq!(page.chosen.as_deref(), Some("new"));
        assert!(!page.menu_open && page.mark_done_asking.is_none() && page.attempts_toggled.is_empty());
        assert_eq!(tabs["t"].chosen.as_deref(), Some("old"));

        // A key with no pane reaches none: the page closed, a task with no tab.
        assert!(pane_mut(None, &mut tabs, &page_key).is_none());
        assert!(pane_mut(Some(&mut page), &mut tabs, &RunPaneKey::Task("u".into())).is_none());
    }

    fn draft(run: &Run, feedback: &str) -> RunDraft {
        RunDraft {
            point: draft_point(run),
            feedback: feedback.into(),
            answer: String::new(),
            answers: None,
        }
    }

    #[test]
    fn a_draft_comes_back_while_the_run_is_where_it_was_written() {
        let mut drafts = FactoryDrafts::default();
        let run = waiting("a");
        drafts.put("a", draft(&run, "Shorter, please"));
        assert_eq!(drafts.take(&run).map(|d| d.feedback), Some("Shorter, please".into()));
        // Taken once.
        assert_eq!(drafts.take(&run), None);
        // An empty draft keeps nothing.
        drafts.put("a", draft(&run, "  "));
        assert_eq!(drafts.take(&run), None);
        // Sent or acted on: dropped.
        drafts.put("a", draft(&run, "x"));
        drafts.drop_run("a");
        assert_eq!(drafts.take(&run), None);
    }

    #[test]
    fn a_draft_is_dropped_once_the_run_moves_on() {
        let bp = Blueprint::builtin();
        let mut drafts = FactoryDrafts::default();
        let run = waiting("a");
        // A new attempt.
        drafts.put("a", draft(&run, "x"));
        let mut moved = run.clone();
        moved.send_feedback(&bp, "y", "2");
        assert_eq!(drafts.take(&moved), None);
        assert_eq!(drafts.take(&run), None, "and it is gone");
        // The same attempt, approved to the end, or answered in place.
        drafts.put("a", draft(&run, "x"));
        let mut done = run.clone();
        done.state = RunState::Completed;
        assert_eq!(drafts.take(&done), None);
        let mut answered = run.clone();
        answered.current_mut().unwrap().exchanges.push(::factory::Exchange {
            question: "q".into(),
            answer: "a".into(),
            asked_at: "1".into(),
            answered_at: "2".into(),
        });
        drafts.put("a", draft(&run, "x"));
        assert_eq!(drafts.take(&answered), None);
        // Other runs' drafts are their own.
        let other = waiting("b");
        drafts.put("a", draft(&run, "for a"));
        drafts.put("b", draft(&other, "for b"));
        assert_eq!(drafts.take(&other).map(|d| d.feedback), Some("for b".into()));
        assert_eq!(drafts.take(&run).map(|d| d.feedback), Some("for a".into()));
    }

    #[test]
    fn answers_left_at_their_recommendations_are_nothing_to_keep() {
        let q = OpenQuestion {
            question: "Which menu?".into(),
            options: vec!["View".into(), "File".into()],
            recommended: Some("View".into()),
            why: None,
        };
        let answers = |chosen: &str, other: &str| AnswersDraft {
            attempt: 0,
            questions: vec![q.clone()],
            chosen: vec![Some(chosen.into())],
            other: vec![other.into()],
        };
        assert!(answers("View", "").is_default());
        assert!(!answers("File", "").is_default());
        assert!(!answers("View", "Help").is_default());
    }

    #[test]
    fn a_reply_box_sends_only_with_text() {
        assert!(has_text("ok"));
        assert!(has_text("  two\nlines "));
        assert!(!has_text(""));
        assert!(!has_text(" \n\t "));
    }

    #[test]
    fn send_answers_shows_only_off_the_recommendation_and_needs_something_to_send() {
        // Every answer the recommendation: Approve, no Send answers.
        assert_eq!(send_answers_button(true, true, true), None);
        assert_eq!(send_answers_button(true, false, false), None);
        // Off it: shown, enabled with an answer or a note.
        assert_eq!(send_answers_button(false, true, false), Some(true));
        assert_eq!(send_answers_button(false, false, true), Some(true));
        assert_eq!(send_answers_button(false, false, false), Some(false));
    }

    #[test]
    fn the_request_line_is_one_line() {
        assert_eq!(request_line("  Fix the login\nbutton\n"), "Fix the login button");
        assert_eq!(request_line("Title\n\n  Body  \n"), "Title Body");
        assert_eq!(request_line(" \n "), "");
    }

    /// A run in `state` whose current attempt has a tab.
    fn in_state(state: RunState) -> Run {
        let mut run = waiting("r");
        run.state = state;
        run.current_mut().unwrap().tab_id = Some(1);
        run
    }

    fn running(stage: &str) -> RunState {
        RunState::Running {
            stage: stage.into(),
        }
    }

    #[test]
    fn the_pill_names_the_state_and_the_stage() {
        assert_eq!(state_pill(&in_state(running("implement"))), "Running · implement");
        let mut paused = in_state(running("implement"));
        paused.paused = true;
        assert_eq!(state_pill(&paused), "Paused · implement");
        assert_eq!(
            state_pill(&in_state(RunState::AwaitingApproval {
                stage: "spec".into()
            })),
            "Needs approval · spec"
        );
        let mut stalled = in_state(running("implement"));
        stalled.stalled(::factory::StallCause::NoResult, "2");
        assert_eq!(state_pill(&stalled), "Needs you · implement");
        assert_eq!(
            state_pill(&in_state(RunState::Failed {
                stage: "implement".into(),
                reason: "boom".into()
            })),
            "Failed · implement"
        );
        let mut stopped = in_state(running("implement"));
        stopped.stop(&::factory::Blueprint::builtin(), "2");
        assert_eq!(state_pill(&stopped), "Stopped · implement");
        assert_eq!(state_pill(&in_state(RunState::Completed)), "Done · triage");
        assert_eq!(
            state_pill(&in_state(RunState::Queued { since: "1".into() })),
            "Queued · triage"
        );
    }

    #[test]
    fn an_ideas_pill_says_it_is_split_or_built() {
        assert_eq!(header_pill(&in_state(RunState::Split { items: 3 }), 0), "split into 3 PRs, one at a time");
        assert_eq!(header_pill(&in_state(RunState::Completed), 3), "built in 3 PRs");
        // A run with no items, and a stopped idea, keep the state's words.
        assert_eq!(header_pill(&in_state(RunState::Completed), 0), "Done · triage");
        let mut stopped = in_state(running("plan"));
        stopped.stop(&::factory::Blueprint::builtin(), "2");
        assert_eq!(header_pill(&stopped, 3), state_pill(&stopped));
        assert!(header_pill(&stopped, 3).starts_with("Stopped"));
    }

    #[test]
    fn the_header_offers_the_controls_the_state_takes() {
        let none = HeaderControls::default();
        let here = StageFacts {
            tab_open: true,
            pause_ready: true,
            agent_idle: true,
        };
        let run = in_state(running("implement"));
        assert_eq!(
            header_controls(&run, here),
            HeaderControls {
                nudge: true,
                pause: true,
                stop: true,
                mark_done: true,
                ..none
            }
        );
        let mut paused = run.clone();
        paused.paused = true;
        assert_eq!(
            header_controls(&paused, here),
            HeaderControls {
                resume: true,
                stop: true,
                mark_done: true,
                ..none
            }
        );
        let mut stalled = run.clone();
        stalled.stalled(::factory::StallCause::NoResult, "2");
        assert_eq!(
            header_controls(&stalled, here),
            HeaderControls {
                nudge: true,
                retry: true,
                stop: true,
                mark_done: true,
                ..none
            }
        );
        assert_eq!(
            header_controls(&waiting("a"), here),
            HeaderControls {
                stop: true,
                mark_done: true,
                ..none
            }
        );
        let mut stopped = run.clone();
        stopped.stop(&::factory::Blueprint::builtin(), "2");
        assert_eq!(
            header_controls(&stopped, here),
            HeaderControls {
                retry: true,
                mark_done: true,
                ..none
            }
        );
        assert_eq!(header_controls(&in_state(RunState::Completed), here), none);
        // Waiting out a usage limit: Continue now, and Stop; no Retry.
        let limited = in_state(RunState::Limited {
            stage: "implement".into(),
            agent: "codex".into(),
            until: "2026-11-29T15:20:00Z".into(),
        });
        assert_eq!(
            header_controls(&limited, here),
            HeaderControls {
                continue_now: true,
                stop: true,
                mark_done: true,
                ..none
            }
        );
        assert_eq!(state_pill(&limited), "Waiting on limit · implement");
        // No tab to reach the agent through: no Nudge or Pause.
        let mut tabless = run.clone();
        tabless.current_mut().unwrap().tab_id = None;
        assert_eq!(
            header_controls(&tabless, here),
            HeaderControls {
                stop: true,
                mark_done: true,
                ..none
            }
        );
    }

    #[test]
    fn a_stall_offers_nudge_only_when_the_agent_went_quiet_in_an_open_tab() {
        let here = StageFacts {
            tab_open: true,
            pause_ready: true,
            agent_idle: true,
        };
        let stalled = |cause| {
            let mut run = in_state(running("implement"));
            run.stalled(cause, "2");
            run
        };
        let no_result = stalled(::factory::StallCause::NoResult);
        assert!(header_controls(&no_result, here).nudge);
        // Its tab was closed since: nothing to type into.
        let closed = StageFacts {
            tab_open: false,
            ..here
        };
        assert!(!header_controls(&no_result, closed).nudge);
        // The agent is gone, or may sit at a folder-trust prompt that the
        // line and Enter would answer: Retry, not Nudge.
        for cause in [
            ::factory::StallCause::Exited,
            ::factory::StallCause::TabClosed,
            ::factory::StallCause::NotStarted,
            ::factory::StallCause::Unreachable,
        ] {
            let c = header_controls(&stalled(cause), here);
            assert!(!c.nudge, "{cause:?}");
            assert!(c.retry, "{cause:?}");
        }
        // A running stage keeps Nudge whatever the pane says.
        assert!(header_controls(&in_state(running("implement")), closed).nudge);
        // Not while its agent is not idle: it may sit at a menu.
        let busy = StageFacts {
            agent_idle: false,
            ..here
        };
        assert!(!header_controls(&in_state(running("implement")), busy).nudge);
        assert!(!header_controls(&no_result, busy).nudge);
    }

    #[test]
    fn pause_is_offered_only_when_the_agent_can_take_escape() {
        let not_ready = StageFacts {
            tab_open: true,
            pause_ready: false,
            agent_idle: true,
        };
        let c = header_controls(&in_state(running("implement")), not_ready);
        assert!(!c.pause, "before the agent reports, or while an answer is typed");
        assert!(c.nudge && c.stop, "the rest stays");
    }

    #[test]
    fn the_menu_is_offered_only_with_an_item_and_here() {
        let running = in_state(running("implement"));
        assert!(menu_offered(&running, true));
        assert!(!menu_offered(&running, false), "another instance, or an older run");
        let failed = in_state(RunState::Failed {
            stage: "implement".into(),
            reason: "boom".into(),
        });
        assert!(menu_offered(&failed, true), "Retry stage");
        assert!(!menu_offered(&in_state(RunState::Completed), true), "nothing to offer");
    }

    #[test]
    fn mark_done_not_offered_when_done_or_split() {
        let here = StageFacts::default();
        // Offered on every run not done yet: running, waiting, failed,
        // stopped, limited, queued and held.
        let mut stopped = in_state(running("implement"));
        stopped.stop(&Blueprint::builtin(), "2");
        for run in [
            in_state(running("implement")),
            waiting("a"),
            in_state(RunState::Failed { stage: "implement".into(), reason: "boom".into() }),
            stopped.clone(),
            in_state(RunState::Limited {
                stage: "implement".into(),
                agent: "codex".into(),
                until: "2026-11-29T15:20:00Z".into(),
            }),
            in_state(RunState::Queued { since: "1".into() }),
            in_state(RunState::Held { on: 1 }),
        ] {
            assert!(header_controls(&run, here).mark_done, "{:?}", run.state);
            assert!(mark_done_offered(&run, 0), "{:?}", run.state);
            assert!(menu_offered(&run, true), "{:?}", run.state);
        }
        // Not once done, nor on a split idea, whose items carry the work
        // (each has its own), stopped or not.
        assert!(!header_controls(&in_state(RunState::Completed), here).mark_done);
        assert!(!header_controls(&in_state(RunState::Split { items: 2 }), here).mark_done);
        assert!(!mark_done_offered(&in_state(RunState::Split { items: 2 }), 2));
        assert!(!mark_done_offered(&stopped, 2), "a stopped idea with its items");
    }

    #[test]
    fn a_run_marked_done_says_so() {
        let mut run = in_state(running("implement"));
        run.mark_done(&Blueprint::builtin(), "200");
        assert_eq!(state_pill(&run), "Done · marked by you");
        assert_eq!(header_pill(&run, 0), "Done · marked by you");
        assert_eq!(group_of(&run), crate::workspace::factory_board::Group::Done);
        // A run that finished on its own keeps its stage.
        assert_eq!(state_pill(&in_state(RunState::Completed)), "Done · triage");
    }

    #[test]
    fn the_pipeline_line_counts_while_active() {
        let bp = Blueprint::builtin();
        let mut run = in_state(running("implement"));
        for stage in ["spec", "implement"] {
            run.attempts.push(::factory::StageAttempt {
                stage: stage.into(),
                ..run.attempts[0].clone()
            });
        }
        assert_eq!(pipeline_label(&bp, &run), "PIPELINE · 4 OF 6");
        run.state = RunState::Completed;
        assert_eq!(pipeline_label(&bp, &run), "PIPELINE");
    }

    #[test]
    fn graph_width_without_list() {
        // The Factory page: the window less the sidebar and its splitter,
        // the run list and its border, and the graph's margin.
        let page = graph_width(1400.0, Some(260.0), true, None);
        assert_eq!(page, 1400.0 - 260.0 - SPLITTER_W - LIST_W - 1.0 - 2.0 * GRAPH_PAD);
        // A task's Factory tab has no list: the tab's width is the graph's.
        let tab = graph_width(1400.0, Some(260.0), false, None);
        assert_eq!(tab, 1400.0 - 260.0 - SPLITTER_W - 2.0 * GRAPH_PAD);
        assert_eq!(tab - page, LIST_W + 1.0);
        // The sidebar closed, and the tool panel beside the tab.
        assert_eq!(graph_width(1400.0, None, false, None), 1400.0 - 2.0 * GRAPH_PAD);
        assert_eq!(
            graph_width(1400.0, None, false, Some(380.0 + SPLITTER_W)),
            1400.0 - 380.0 - SPLITTER_W - 2.0 * GRAPH_PAD
        );
    }

    #[test]
    fn a_task_tab_graph_leaves_room_for_both_rails() {
        use crate::workspace::ui::rail::{LEFT_RAIL_W, TOOL_RAIL_W};
        // The sidebar open, no tool panel: the tools rail is still there.
        assert_eq!(
            task_tab_graph_width(1400.0, Some(260.0), None),
            1400.0 - LEFT_RAIL_W - TOOL_RAIL_W - 260.0 - SPLITTER_W - 2.0 * GRAPH_PAD
        );
        // The tool panel beside the tab, the sidebar folded.
        assert_eq!(
            task_tab_graph_width(1400.0, None, Some(380.0 + SPLITTER_W)),
            1400.0 - LEFT_RAIL_W - TOOL_RAIL_W - 380.0 - SPLITTER_W - 2.0 * GRAPH_PAD
        );
    }

    #[test]
    fn a_task_pane_settles_on_its_newest_run() {
        let runs = ["new", "old"];
        let settle = |chosen, wanted, follow, more_coming| settle_choice(&runs, chosen, wanted, follow, more_coming);
        // Nothing chosen yet: the newest.
        assert_eq!(settle(None, None, true, false), (Some("new".into()), false));
        // A run gone from the board (its task's runs deleted): the newest.
        assert_eq!(settle(Some("gone"), None, false, false), (Some("new".into()), false));
        // Asked for a run before the board listed it: chosen once listed,
        // even an older one...
        assert_eq!(settle(Some("new"), Some("old"), true, false), (Some("old".into()), false));
        assert_eq!(settle(Some("old"), Some("old"), true, true), (None, false));
        // ...kept while a load is still coming (the run shown meanwhile
        // stays), dropped once none is.
        assert_eq!(settle(Some("old"), Some("later"), true, true), (None, true));
        assert_eq!(settle(Some("new"), Some("later"), true, false), (None, false));
        // No run listed (the board not read yet): nothing to choose.
        assert_eq!(settle_choice(&[], None, None, true, false), (None, false));
        assert_eq!(settle_choice(&[], Some("x"), None, true, false), (None, false));
    }

    #[test]
    fn a_task_tab_follows_the_newest_run_until_one_is_picked() {
        let runs = ["new", "old"];
        // Following: a newer run (started again, or a split idea's next
        // item) takes over from the one shown.
        assert_eq!(settle_choice(&runs, Some("old"), None, true, false), (Some("new".into()), false));
        assert_eq!(settle_choice(&runs, Some("new"), None, true, false), (None, false));
        // Picked in the tab's picker: it stays, older or not.
        assert_eq!(settle_choice(&runs, Some("old"), None, false, false), (None, false));
        assert_eq!(settle_choice(&runs, Some("new"), None, false, false), (None, false));

        // Who chose decides whether the tab follows from then on: a pick in
        // the picker never does, the newest run included...
        assert!(!follows_after(RunChoice::Picker, Some("new"), "new"));
        assert!(!follows_after(RunChoice::Picker, Some("new"), "old"));
        // ...the run bar's Open in Factory, Answer or Review does when it
        // names the newest run, and sticks to any other.
        assert!(follows_after(RunChoice::Bar, Some("new"), "new"));
        assert!(!follows_after(RunChoice::Bar, Some("new"), "old"));
        // Not listed yet (a run just started): followed once it is, since
        // the newest listed then is the one asked for.
        assert!(!follows_after(RunChoice::Bar, None, "started"));
    }

    #[test]
    fn an_empty_draft_never_wipes_one_kept() {
        // The page left run `a` with text; a task's Factory tab, on `a`
        // with nothing typed, then moves to another run: the page's text
        // stays for `a`.
        let mut drafts = FactoryDrafts::default();
        let run = waiting("a");
        drafts.put("a", draft(&run, "from the page"));
        drafts.put("a", draft(&run, ""));
        assert_eq!(drafts.take(&run).map(|d| d.feedback), Some("from the page".into()));
    }

    /// A run of task `t` with attempts of `(stage, tab)`, oldest first.
    fn with_tabs(attempts: &[(&str, Option<u64>)]) -> Run {
        use crate::workspace::factory_board::tests::{attempt, run};
        let mut r = run("a", "1", RunState::Completed);
        r.attempts = attempts
            .iter()
            .map(|(stage, tab)| {
                let mut a = attempt(stage, "1", None);
                a.tab_id = *tab;
                a
            })
            .collect();
        r
    }

    const MEMBER: &str = "task:t:member:w1";

    #[test]
    fn a_stage_double_click_goes_to_its_newest_attempts_tab() {
        let run = with_tabs(&[("spec", Some(1)), ("implement", Some(2)), ("spec", Some(3))]);
        let found = stage_terminal(&run, None, "spec", Some(MEMBER), |_, _| true);
        assert_eq!(
            found,
            Ok(StageTerminal {
                task_id: "t".into(),
                worktree_id: "w1".into(),
                tab_id: 3,
            })
        );
        // The pane set asked about is the run's member's.
        let asked = std::cell::RefCell::new(Vec::new());
        let _ = stage_terminal(&run, None, "implement", Some(MEMBER), |key, tab| {
            asked.borrow_mut().push((key.to_string(), tab));
            true
        });
        assert_eq!(asked.into_inner(), vec![(MEMBER.to_string(), 2)]);
    }

    #[test]
    fn a_stage_with_no_attempt_has_not_started() {
        let run = with_tabs(&[("spec", Some(1))]);
        assert_eq!(
            stage_terminal(&run, None, "implement", Some(MEMBER), |_, _| true),
            Err(StageTerminalMiss::NotStarted)
        );
        assert_eq!(
            StageTerminalMiss::NotStarted.note("implement"),
            "The implement stage hasn't started."
        );
    }

    #[test]
    fn attempts_without_a_tab_are_skipped() {
        // The newest attempt never got its tab: the one before it did.
        let run = with_tabs(&[("spec", Some(4)), ("spec", None)]);
        assert_eq!(
            stage_terminal(&run, None, "spec", Some(MEMBER), |_, _| true).map(|t| t.tab_id),
            Ok(4)
        );
        // No attempt of it has one: it has not started, as far as a
        // terminal goes.
        let run = with_tabs(&[("spec", None)]);
        assert_eq!(
            stage_terminal(&run, None, "spec", Some(MEMBER), |_, _| true),
            Err(StageTerminalMiss::NotStarted)
        );
    }

    #[test]
    fn a_tab_gone_from_the_pane_is_closed() {
        // The newest attempt's tab is closed: an older one's still open is
        // not gone to instead.
        let run = with_tabs(&[("spec", Some(1)), ("spec", Some(2))]);
        assert_eq!(
            stage_terminal(&run, None, "spec", Some(MEMBER), |_, tab| tab == 1),
            Err(StageTerminalMiss::Closed)
        );
        assert_eq!(
            StageTerminalMiss::Closed.note("spec"),
            "The spec stage's terminal is closed."
        );
        // The member is gone, or its key is not a member's.
        assert_eq!(
            stage_terminal(&run, None, "spec", None, |_, _| true),
            Err(StageTerminalMiss::Closed)
        );
        assert_eq!(
            stage_terminal(&run, None, "spec", Some("main:repo"), |_, _| true),
            Err(StageTerminalMiss::Closed)
        );
    }

    #[test]
    fn a_stage_the_app_runs_has_no_terminal() {
        let bp = Blueprint::builtin();
        assert!(bp.stage("handoff").is_some_and(|st| bp.is_foreman(st)));
        // It ran, but no agent ever got a tab for it.
        let run = with_tabs(&[("spec", Some(1)), ("handoff", None)]);
        assert_eq!(
            stage_terminal(&run, Some(&bp), "handoff", Some(MEMBER), |_, _| true),
            Err(StageTerminalMiss::AppRun)
        );
        // Nor before it ran.
        let run = with_tabs(&[("spec", Some(1))]);
        assert_eq!(
            stage_terminal(&run, Some(&bp), "handoff", Some(MEMBER), |_, _| true),
            Err(StageTerminalMiss::AppRun)
        );
        assert_eq!(
            StageTerminalMiss::AppRun.note("handoff"),
            "The handoff stage is run by the app; it has no terminal."
        );
        // An agent stage of the same workflow still goes to its tab, or has
        // not started.
        assert_eq!(
            stage_terminal(&run, Some(&bp), "spec", Some(MEMBER), |_, _| true).map(|t| t.tab_id),
            Ok(1)
        );
        assert_eq!(
            stage_terminal(&run, Some(&bp), "implement", Some(MEMBER), |_, _| true),
            Err(StageTerminalMiss::NotStarted)
        );
    }
}
