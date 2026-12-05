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
//! board's refresh and the run's header and graph; the run list is
//! `factory_list`'s, the graph's geometry and painting `factory_graph`'s,
//! the stage record under it `factory_record`'s.

use std::collections::HashMap;
use std::time::Duration;

use ::factory::{
    Blueprint, OpenQuestion, ReviewAnswer, Run, RunState, StallCause, layout,
};

use super::super::*;
use super::factory_graph::{
    BoxLook, GraphGeometry, graph_geometry, hide_untaken_skips, paint_edges, stage_box, stage_icon,
    with_loose_stages,
};
use super::factory_list::{group_color, group_label};
use super::factory_record::{new_markdown, quiet_button, refresh_markdown};
use super::factory_skill::SkillCardView;
use super::rail::factory_list_in_panel;
use super::toggled;
use crate::workspace::factory::{chain_allows_mark_done, run_stage, skill_store, stage_agent_named, workflow_named};
use crate::workspace::factory_board::{
    BoardEntry, task_runs, CurrentTone, EntryWorkflow, ReviewBrief, RowAction, RowMarkDone, StageMark, answers_match,
    display_stamp, row_mark_done,
    edge_label,
    group_of, grouped, idea_duration, idea_items, idea_state_text, keep_chosen, local_offset_secs,
    newest_waiting, permissions_label, pr_url,
    progress_label,
    review_brief, row_action, row_line, stage_about, stage_mark, stage_status, tile_risk,
    workflow_display_name, RISK_HIGH,
};
use crate::workspace::factory_load::{
    BoardRead, BoardRequest, GraphKey, LoadDone, LoadStart, Memo, SkillRequest, graph_layout, read_board,
};

/// The running stage box's glow alpha at the peak of its breath.
const GLOW_ALPHA: f32 = 0.35;

/// How often the board is re-read from disk while the view, or a task's
/// Factory tab, is on screen, for the runs other openOrchestra instances
/// drive (this one's own saves refresh it at once).
const BOARD_REFRESH: Duration = Duration::from_secs(5);

/// The run list's width; the run's graph and record take the rest.
const LIST_W: f32 = 280.0;

/// The space around the graph.
const GRAPH_PAD: f32 = 10.0;

/// The lines of a run's request its header shows until **Show full
/// request**.
const REQUEST_LINES: usize = 2;
/// The characters of a run's request its header shows until **Show full
/// request**: about two lines of one long paragraph.
const REQUEST_CHARS: usize = 180;
/// The height a run's whole request takes in its header before it scrolls:
/// about twelve lines.
const REQUEST_EXPANDED_MAX_H: f32 = 240.0;
/// The least height of a run's record: on a short pane it gives way down
/// to this, then the header and graph above it scroll.
const RECORD_MIN_H: f32 = 120.0;
/// The open stage's ring in a run's graph: its width (before scaling) and
/// how strongly it shows the text colour.
const SELECTED_RING_W: f32 = 2.0;
const SELECTED_RING_ALPHA: f32 = 0.85;

/// The edge and fill of a stage box in a run's graph, given whether it is
/// the open stage: it keeps its state colour edge (the ring marks it) and
/// takes the raised fill.
fn open_stage_colors(open: bool, edge: Rgba, fill: Rgba, raised: Rgba) -> (Rgba, Rgba) {
    if open { (edge, raised) } else { (edge, fill) }
}

/// A failed run's Retry tooltip.
pub(super) const RETRY_TIP: &str =
    "Reruns the stage with this run's own prompt. To use a changed prompt, start a new run.";

/// The confirm **Mark as done** asks first, with **Cancel** and **Mark as
/// done**.
const MARK_DONE_QUESTION: &str =
    "Mark this run as done? Its agent is stopped and the run won't continue.";

/// The header's state pill of a run marked done by hand.
const MARKED_DONE_PILL: &str = "Done · marked by you";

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
fn workflow_note(source: WorkflowSource, snapshot_late: bool) -> Option<&'static str> {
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
    run_id: String,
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
    /// workflow, attempts or reruns change (see [`graph_layout`]).
    graph_layout: std::cell::RefCell<Memo<GraphKey, ::factory::Layout>>,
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
    request_expanded: bool,
    /// The graph shows the routes that skip columns and that the run never
    /// took (**Show skip routes**). For as long as the pane is kept.
    pub(super) show_skip_routes: bool,
    /// The graph's sideways scroll: a long workflow is wider than the pane.
    graph_scroll: gpui::ScrollHandle,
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
    record_scroll: gpui::ScrollHandle,
    /// The scroll of the block above the record (the header, the skill
    /// card and the graph), which scrolls only on a pane too short for it,
    /// the record's least height and the footer.
    top_scroll: gpui::ScrollHandle,
    /// The next frame scrolls the graph to the open stage's box (a run or a
    /// stage was just chosen), once the graph has been laid out.
    graph_reveal: std::cell::Cell<bool>,
    /// The run header's ⋯ menu is open.
    pub(super) menu_open: bool,
    /// Where the press on the ⋯ button that is being handled landed, so the
    /// open menu's outside-press handler leaves that press to the button.
    menu_press: Option<gpui::Point<Pixels>>,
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
fn reveal_offset(offset: f32, left: f32, width: f32, pane: f32, content: f32) -> f32 {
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

/// A thin bar under a graph wider than its pane: where the pane is along
/// the `content`-wide graph, which scrolls sideways. Read as it is painted,
/// so it follows the scroll.
fn graph_scroll_bar(handle: &gpui::ScrollHandle, content: Pixels, hx: &HarnessTheme) -> impl IntoElement {
    let handle = handle.clone();
    let (track, thumb) = (hx.border, hx.border2);
    gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let pane = handle.bounds().size.width;
            if pane <= px(0.0) || content <= pane {
                return;
            }
            let radius = bounds.size.height / 2.0;
            window.paint_quad(gpui::fill(bounds, track).corner_radii(radius));
            let thumb_w = bounds.size.width * (pane / content);
            let pos = (-f32::from(handle.offset().x) / f32::from(content - pane)).clamp(0.0, 1.0);
            let x = bounds.origin.x + (bounds.size.width - thumb_w) * pos;
            let at = gpui::Bounds::new(gpui::point(x, bounds.origin.y), gpui::size(thumb_w, bounds.size.height));
            window.paint_quad(gpui::fill(at, thumb).corner_radii(radius));
        },
    )
    .flex_none()
    .h(px(4.0))
    .mx(px(GRAPH_PAD))
    .mb(px(6.0))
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
            show_skip_routes: false,
            graph_scroll: gpui::ScrollHandle::new(),
            scrolls: std::cell::RefCell::new(HashMap::new()),
            record_scroll: gpui::ScrollHandle::new(),
            top_scroll: gpui::ScrollHandle::new(),
            graph_reveal: std::cell::Cell::new(true),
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
            self.feedback = Some(note_editor("What should change before you approve?", &text, window, cx));
        }
        if self.answer.is_none() {
            let text = std::mem::take(&mut self.box_seeds.1);
            self.answer = Some(note_editor("Your answer…", &text, window, cx));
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
        self.menu_open = false;
        self.mark_done_asking = None;
        self.scrolls.borrow_mut().clear();
        self.graph_reveal.set(true);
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

/// What a run header shows of `request` until **Show full request**: its first
/// [`REQUEST_LINES`] lines, cut at [`REQUEST_CHARS`] characters, and
/// whether that leaves some of it out.
fn request_preview(request: &str) -> (String, bool) {
    let lines: Vec<&str> = request.trim().lines().collect();
    let mut longer = lines.len() > REQUEST_LINES;
    // Trimmed, so a blank line after a title does not take the second line.
    let mut shown = lines[..lines.len().min(REQUEST_LINES)]
        .join("\n")
        .trim_end()
        .to_string();
    if let Some((cut, _)) = shown.char_indices().nth(REQUEST_CHARS) {
        shown.truncate(cut);
        shown = format!("{}…", shown.trim_end());
        longer = true;
    }
    (shown, longer)
}

/// The run header's state pill: `Running · implement`, `Paused ·
/// implement`, `Needs approval · spec`, `Needs you · implement`, `Failed ·
/// implement`, `Stopped · implement`, `Queued · implement`, `Done ·
/// handoff`; `Done · marked by you` for a run marked done by hand.
fn state_pill(run: &Run) -> String {
    if run.state == RunState::Completed && run.marked_done_at.is_some() {
        return MARKED_DONE_PILL.to_string();
    }
    let word = match &run.state {
        RunState::Running { .. } if run.paused => "Paused",
        RunState::AwaitingApproval { .. } => "Needs approval",
        RunState::Queued { .. } => "Queued",
        RunState::Failed { .. } if run.is_stopped() => "Stopped",
        _ => group_label(group_of(run)),
    };
    match run_stage(run) {
        stage if stage.is_empty() => word.to_string(),
        stage => format!("{word} · {stage}"),
    }
}

/// The run header's pill: an idea's (`items`: how many it has) while it
/// builds or once built, as its list row says it ([`idea_state_text`]),
/// else [`state_pill`]'s.
fn header_pill(run: &Run, items: usize) -> String {
    if run.state == RunState::Completed && run.marked_done_at.is_some() {
        return state_pill(run);
    }
    idea_state_text(run, items).unwrap_or_else(|| state_pill(run))
}

/// Which of the run header's controls a run's state takes (before whether
/// this instance may act on it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct HeaderControls {
    /// While its agent is idle (see [`StageFacts::agent_idle`]), and the
    /// stage runs and is not paused and its attempt has a tab, or the run
    /// stalled because its agent went quiet without a result and that tab
    /// is still open.
    nudge: bool,
    /// While the stage runs, is not paused, its attempt has a tab and its
    /// agent can take Escape (see [`StageFacts::pause_ready`]).
    pause: bool,
    /// While paused.
    resume: bool,
    /// **Continue now**: while it waits out its agent's usage limit.
    continue_now: bool,
    /// The ⋯ menu's **Retry stage**: while it needs you or failed.
    retry: bool,
    /// The ⋯ menu's **Stop run**: while active.
    stop: bool,
    /// The ⋯ menu's **Mark as done**: until the run completed, except on a
    /// split idea ([`mark_done_offered`]).
    mark_done: bool,
}

impl HeaderControls {
    /// The ⋯ menu has an item.
    fn menu(&self) -> bool {
        self.retry || self.stop || self.mark_done
    }
}

/// Whether run `run`, an idea with `items` items when it was split, offers
/// **Mark as done**: running, waiting on you, failed (stopped too), limited,
/// queued or held. Not once completed, nor on an idea split into items,
/// stopped or not: its items carry the work, and each has its own.
fn mark_done_offered(run: &Run, items: usize) -> bool {
    items == 0 && !matches!(run.state, RunState::Completed | RunState::Split { .. })
}

/// What the workspace knows of a run's current attempt beyond its run.json,
/// for [`header_controls`].
#[derive(Debug, Clone, Copy, Default)]
struct StageFacts {
    /// The attempt's tab is open in the task's member pane.
    tab_open: bool,
    /// Its agent has reported and no answer is being typed into it, so a
    /// Pause's Escape lands on the agent: never on a folder-trust prompt
    /// (which it would exit) or on an answer's line (which it could wipe).
    pause_ready: bool,
    /// Its agent's signal is idle ([`super::super::factory::nudge_ready`]):
    /// a waiting one sits at a prompt or menu, where a Nudge's line could
    /// pick an option.
    agent_idle: bool,
}

/// Whether the run header shows its ⋯ menu for `run`: this instance moves
/// it on (`acts`: it drives the task's newest run, or a split idea) and the
/// menu has an item.
fn menu_offered(run: &Run, acts: bool) -> bool {
    acts && header_controls(run, StageFacts::default()).menu()
}

/// Whether `run` is parked because its agent stopped without writing its
/// result ([`StallCause::NoResult`]): its agent is still there to nudge,
/// unlike one that exited, never started or lost its tab.
fn stalled_without_result(run: &Run) -> bool {
    run.is_stalled()
        && matches!(&run.state, RunState::NeedsYou { stage, question }
            if *question == StallCause::NoResult.question(stage))
}

fn header_controls(run: &Run, facts: StageFacts) -> HeaderControls {
    let running = matches!(run.state, RunState::Running { .. });
    // Nudge and Pause reach the agent through its tab: none for a foreman
    // stage, or before the stage's tab opens.
    let tab = run.current().is_some_and(|a| a.tab_id.is_some());
    HeaderControls {
        nudge: tab
            && facts.agent_idle
            && ((running && !run.paused) || (stalled_without_result(run) && facts.tab_open)),
        pause: tab && running && !run.paused && facts.pause_ready,
        resume: running && run.paused,
        continue_now: matches!(run.state, RunState::Limited { .. }),
        retry: matches!(run.state, RunState::NeedsYou { .. } | RunState::Failed { .. }),
        stop: run.is_active(),
        // An idea's items are not known here: its header leaves it out
        // ([`mark_done_offered`]).
        mark_done: mark_done_offered(run, 0),
    }
}

/// The graph's header line: `PIPELINE · 4 OF 5` (the current stage's
/// column among the workflow's) while the run is active, else `PIPELINE`.
fn pipeline_label(bp: &Blueprint, run: &Run) -> String {
    match progress_label(bp, run).rsplit_once(" · ") {
        Some((_, count)) => format!("PIPELINE · {}", count.to_uppercase()),
        None => "PIPELINE".to_string(),
    }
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
/// New Task dialog makes its brief but shorter (2 to
/// [`super::factory_record::NOTE_MAX_LINES`] lines, then it scrolls), as it
/// sits in the footer pinned under the record, starting with `text`.
fn note_editor(placeholder: &str, text: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::auto_height(2, super::factory_record::NOTE_MAX_LINES as usize, window, cx);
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

/// An open question's single-line "Other…" box, starting with `text`.
fn other_editor(text: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut e = Editor::single_line(window, cx);
        e.set_placeholder_text("Other…", window, cx);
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
            pane.graph_reveal.set(true);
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
            view.pane.graph_reveal.set(true);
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
    fn open_factory_stage(&mut self, key: &RunPaneKey, stage: &str, cx: &mut Context<Self>) {
        if let Some(pane) = self.run_pane_mut(key) {
            pane.open_stage = Some(stage.to_string());
            pane.graph_reveal.set(true);
            self.sync_factory_tabs(key, cx);
            cx.notify();
        }
    }

    /// Double-click on `stage`'s box in run pane `key`'s graph: select the
    /// member the run works in (leaving the Factory page) and bring the tab
    /// of the stage's newest attempt to the front. When it has none, or it
    /// was closed, a note says so and nothing else changes.
    fn open_factory_stage_terminal(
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
    fn factory_refresh_wanted(&self) -> bool {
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
            pane.graph_reveal.set(true);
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
            pane.graph_reveal.set(true);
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

    /// The Factories need-you count and a one-line summary, from the board
    /// the view shows.
    pub(crate) fn factory_entry_summary(&self) -> (usize, String) {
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

    fn render_factory_empty(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let blocked = start_run_blocked(!self.data.repos.is_empty());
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
                    .text_sm()
                    .when(blocked.is_none(), |d| {
                        d.bg(tint(hx.accent, 0.16))
                            .text_color(hx.accent)
                            .cursor_pointer()
                            .hover(|d| d.bg(tint(hx.accent, 0.24)))
                            .on_click(cx.listener(|ws, _, window, cx| {
                                ws.start_factory_run_from_view(window, cx)
                            }))
                    })
                    .when(blocked.is_some(), |d| d.bg(hx.surface).text_color(hx.tx2))
                    .child("Start a factory run"),
            )
            .children(blocked.map(|why| div().text_xs().text_color(hx.tx2).child(why)))
    }

    /// The width run pane `key`'s graph may take ([`graph_width`]): on the
    /// page, the window less the left rail, the sidebar and the page's own run
    /// list unless the sidebar shows it (the tool panel and the tools rail
    /// are hidden while the page is open); in a task's Factory tab, the
    /// tab's width ([`task_tab_graph_width`]).
    fn factory_graph_width(&self, key: &RunPaneKey, window: &Window) -> f32 {
        let window_w = f32::from(window.viewport_size().width);
        let sidebar = self.prefs.sidebar_open.then_some(self.prefs.sidebar_width);
        match key {
            RunPaneKey::Page => {
                let list = !factory_list_in_panel(self.prefs.sidebar_open, self.prefs.rail_section);
                graph_width(window_w - super::rail::LEFT_RAIL_W, sidebar, list, None)
            }
            RunPaneKey::Task(_) => {
                let panel = (self.prefs.diff_open && !self.tools_maximized)
                    .then_some(self.diff_width_shown(window) + SPLITTER_W);
                task_tab_graph_width(window_w, sidebar, panel)
            }
        }
    }

    /// Run pane `key`'s (`pane`) chosen run: its header, its graph and the
    /// open stage's record. Every control in it acts on that pane.
    pub(crate) fn render_factory_run(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(e) = pane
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
        pane.prune_scrolls();
        let (bp, source) = match pane.drawn.as_ref().filter(|d| d.run_id == e.run.id) {
            Some(d) => (&d.blueprint, d.source),
            None => (
                workflow_named(&self.factory.workflows, &e.run.blueprint),
                WorkflowSource::Current,
            ),
        };
        let note = workflow_note(source, e.run.snapshot_late);
        let task_kind = self.factory_task_kind(&e.task_id);
        let mut l = graph_layout(&mut pane.graph_layout.borrow_mut(), bp, &e.run, |reruns| {
            with_loose_stages(
                layout(bp, reruns),
                e.run.attempts.iter().map(|a| a.stage.as_str()),
            )
        });
        let path = e.run.path();
        if !pane.show_skip_routes {
            hide_untaken_skips(&mut l, &path);
        }
        let geom = graph_geometry(&l, &path, px(self.factory_graph_width(key, window)), |edge| {
            edge_label(bp, Some(&e.run), edge)
        });
        // The open stage's controls, while the run waits on it: pinned
        // under the record so they are on screen however long the review
        // and the attempts above them are.
        let footer = self.render_factory_footer(pane, key, e, hx, cx);
        let has_footer = footer.is_some();
        let header = self.render_factory_header(pane, key, e, note, hx, cx);
        // The graph is scrolled to the open stage once its pane has a width
        // (see `render_factory_graph`); on the view's first frame it has
        // none yet, so ask for the next one.
        if pane.graph_reveal.get() {
            window.request_animation_frame();
        }
        // Height gives way in this order: the record down to its least,
        // then this block (it scrolls), never the footer. Its children sit
        // in a column that never shrinks, so they keep their own heights.
        let top = div()
            .id("factory-run-top")
            .track_scroll(&pane.top_scroll)
            .flex()
            .flex_col()
            .flex_shrink_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .child(header)
                    // Near the top, so the owner sees it whatever the record shows.
                    .children(self.render_skill_card(pane, key, e, hx, cx))
                    .children(self.render_mark_done_question(pane, key, e, hx, cx))
                    .child(self.render_factory_graph(pane, key, e, bp, &geom, task_kind.as_ref(), hx, cx))
                    .children(
                        (geom.size().width + px(2.0 * GRAPH_PAD)
                            > px(self.factory_graph_width(key, window) + 2.0 * GRAPH_PAD))
                        .then(|| graph_scroll_bar(&pane.graph_scroll, geom.size().width + px(2.0 * GRAPH_PAD), hx)),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(top)
            .child(
                div()
                    .id("factory-record")
                    .track_scroll(&pane.record_scroll)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(RECORD_MIN_H))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(hx.border)
                    .child(self.render_factory_record(
                        pane,
                        key,
                        e,
                        bp,
                        task_kind.as_ref(),
                        super::factory_record::panel_max_h(
                            Some(f32::from(pane.record_scroll.bounds().size.height)),
                            f32::from(window.viewport_size().height),
                        ),
                        hx,
                        cx,
                    ))
                    // Without a footer the record's last attempt can sit at
                    // the bottom right, where the conductor stands by
                    // default: leave room to scroll it up above him.
                    .when(!has_footer, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .h(px(self.conductor_scroll_clearance(window))),
                        )
                    }),
            )
            .children(footer.map(|controls| {
                // It cannot scroll out from under the conductor, so it
                // leaves him room on its right while he stands on it.
                let clearance = self.conductor_footer_clearance(window);
                div()
                    .id("factory-footer")
                    .flex_none()
                    .border_t_1()
                    .border_color(hx.border)
                    .bg(hx.bg0)
                    .p_3()
                    .pr(px(clearance.max(12.0)))
                    .child(controls)
            }))
            .into_any_element()
    }

    /// The chosen run's header: its task name with its colour and a pill of
    /// its state, **Open task** and the run's controls; its repo, workflow
    /// and start; its request (the start of it until **Show full
    /// request**); and `note` under them.
    fn render_factory_header(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        note: Option<&'static str>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (preview, longer) = request_preview(&e.run.request);
        let request = if pane.request_expanded {
            e.run.request.trim().to_string()
        } else {
            preview
        };
        let toggle = longer.then(|| {
            let label = if pane.request_expanded {
                "Show less"
            } else {
                "Show full request"
            };
            let accent = hx.accent;
            div()
                .id("factory-request-toggle")
                .role(gpui::Role::Button)
                .aria_label(label)
                .aria_expanded(pane.request_expanded)
                .text_xs()
                .text_color(hx.tx2)
                .cursor_pointer()
                .hover(move |d| d.text_color(accent))
                .on_click(cx.listener({
                    let key = key.clone();
                    move |ws, _, _, cx| {
                        if let Some(pane) = ws.run_pane_mut(&key) {
                            pane.request_expanded = !pane.request_expanded;
                            cx.notify();
                        }
                    }
                }))
                .child(label)
        });
        // `REQUEST`, then the request; none for a run with no request.
        let request_row = (!request.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx2)
                        .child("REQUEST"),
                )
                .child({
                    let id = gpui::SharedString::from("factory-request");
                    div()
                        .id(id.clone())
                        .min_w_0()
                        .text_sm()
                        .text_color(hx.tx1)
                        // A long request scrolls in place, so the graph and
                        // Show less stay on screen.
                        .when(pane.request_expanded, |d| {
                            super::factory_record::contain_scroll(d, &pane.scroll(&id))
                                .max_h(px(REQUEST_EXPANDED_MAX_H))
                                .overflow_y_scroll()
                        })
                        .child(request)
                })
                .children(toggle)
        });
        let color = group_color(group_of(&e.run), hx);
        let now = now_secs();
        let started = display_stamp(&e.run.created_at, now, local_offset_secs());
        // An idea's items: its pill and time are the chain's.
        let items: Vec<&Run> = idea_items(&self.factory_board, e).into_iter().map(|i| &i.run).collect();
        let task_id = e.task_id.clone();
        // The task's sidebar colour, beside its name.
        let swatch = self
            .data
            .tasks
            .iter()
            .find(|t| t.id == e.task_id)
            .map(|t| rgb(SWATCHES[(t.color as usize) % SWATCHES.len()]));
        let title = div()
            .flex()
            .flex_1()
            .items_center()
            .gap_2()
            .min_w_0()
            .children(swatch.map(|c| div().flex_none().size(px(10.0)).rounded_sm().bg(c)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(e.task_name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .rounded_full()
                    .text_xs()
                    .text_color(color)
                    .bg(tint(color, 0.16))
                    .child(header_pill(&e.run, items.len())),
            );
        let text = |t: String| div().flex_none().child(t);
        // `repo · workflow · started 9:46pm · running for 7h 9m`, wrapping
        // between its parts on a narrow pane. The task is the title.
        let parts = [
            Some(e.repo.clone()),
            Some(workflow_display_name(&e.run.blueprint).to_string()),
            Some(format!("started {started}")),
            idea_duration(&e.run, &items, now),
            // The level the run's own copy of the workflow was started at.
            match &e.workflow {
                EntryWorkflow::Own(bp) => Some(format!("{} permissions", permissions_label(bp.permissions))),
                _ => None,
            },
        ];
        let mut meta_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_1p5()
            .gap_y_0p5()
            .min_w_0()
            .text_xs()
            .text_color(hx.tx2);
        // Then the run's verify words (`risk low · proof ✓`), as its row
        // shows them after its PR state; `risk high` in the warning colour.
        let words = e
            .verify_words
            .iter()
            .copied()
            .filter(|_| e.run.state == RunState::Completed);
        let parts = parts
            .into_iter()
            .flatten()
            .map(|p| (p, hx.tx2))
            .chain(words.map(|w| {
                let color = if w == RISK_HIGH { hx.amber } else { hx.tx2 };
                (w.to_string(), color)
            }));
        for (i, (part, color)) in parts.enumerate() {
            if i > 0 {
                meta_row = meta_row.child(text("·".to_string()));
            }
            meta_row = meta_row.child(text(part).text_color(color));
        }
        // An archived task has nothing left to open. While the current
        // stage's agent tab is open, Open task brings it to the front.
        let open_task = (!e.archived).then(|| {
            let stage_tab = self.factory_stage_tab(e);
            let tooltip = if stage_tab.is_some() {
                "Show the task, at the current stage's agent tab"
            } else {
                "Show the task"
            };
            fv_button("factory-open-task", "Open task", false, true, hx)
                .tooltip(tip(tooltip))
                .on_click(cx.listener(move |ws, _, window, cx| match &stage_tab {
                    Some((worktree_id, tab_id)) => {
                        ws.open_factory_attempt_tab(&task_id, worktree_id, *tab_id, window, cx)
                    }
                    None => ws.select(
                        Selection::Task {
                            task_id: task_id.clone(),
                            member_id: None,
                        },
                        window,
                        cx,
                    ),
                }))
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1p5()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .child(title)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1p5()
                            .children(open_task)
                            .children(self.render_factory_run_controls(pane, key, e, hx, cx)),
                    ),
            )
            .child(meta_row)
            .children(request_row)
            .children(note.map(|note| div().text_xs().text_color(hx.tx2).child(note)))
    }

    /// The current attempt's agent tab of run `e` (its worktree and tab),
    /// while it is open in the task's member pane, as the record's Open
    /// terminal button finds it. A foreman attempt never had one.
    fn factory_stage_tab(&self, e: &BoardEntry) -> Option<(String, u64)> {
        let tab_id = e.run.current().and_then(|a| a.tab_id)?;
        self.task_store
            .get(&e.task_id)
            .and_then(|t| t.members.first())
            .map(|m| m.worktree_id.clone())
            .filter(|worktree_id| {
                let key = a2a_broker::task_member_pane_key(&e.task_id, worktree_id);
                self.factory_tab_open(&key, tab_id)
            })
            .map(|worktree_id| (worktree_id, tab_id))
    }

    /// The run header's controls, when this instance may act on run `e` and
    /// its task is not archived: **Nudge**, **Pause**
    /// or **Resume**, and **⋯** with **Retry stage**, **Stop run** and
    /// **Mark as done**, each
    /// while the run's state takes it. Only a task's newest run is moved on,
    /// as in the run list and the record.
    fn render_factory_run_controls(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let run_id = e.run.id.clone();
        if e.archived || !self.factory_acts_here(&run_id) {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Open task (the header) brings the stage's tab forward.
        let tab_open = self.factory_stage_tab(e).is_some();
        // A split idea is moved on as a whole, through its chain (Stop
        // stops it, Retry resumes it), though its items take the actions.
        let items = idea_items(&self.factory_board, e);
        if !e.newest && items.is_empty() {
            return out;
        }
        if !items.is_empty() {
            out.push(self.render_factory_restack(e, &items, hx, cx));
        }
        let facts = StageFacts {
            tab_open,
            pause_ready: self.factory_pause_ready(&run_id),
            agent_idle: self.factory_nudge_ready(&run_id),
        };
        let mut controls = header_controls(&e.run, facts);
        controls.mark_done &= mark_done_offered(&e.run, items.len());
        // Held for its verification skill: its card under the header has
        // **Approve skill** (`render_skill_card`).
        if controls.nudge {
            let id = run_id.clone();
            out.push(
                fv_button("factory-nudge", "Nudge", false, true, hx)
                    .tooltip(tip("Remind the agent to write its result"))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.factory_nudge(&id, window, cx)))
                    .into_any_element(),
            );
        }
        if controls.pause {
            let can = self.factory_can_pause();
            let id = run_id.clone();
            out.push(
                fv_button("factory-pause", "Pause", false, can, hx)
                    .when(can, |d| {
                        d.tooltip(tip("Interrupt the agent")).on_click(cx.listener(
                            move |ws, _, window, cx| ws.factory_pause(&id, window, cx),
                        ))
                    })
                    .when(!can, |d| d.tooltip(tip("Pausing needs tmux")))
                    .into_any_element(),
            );
        }
        if controls.resume {
            let id = run_id.clone();
            out.push(
                fv_button("factory-resume", "Resume", true, true, hx)
                    .tooltip(tip("Tell the agent to carry on"))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.factory_resume(&id, window, cx)))
                    .into_any_element(),
            );
        }
        if controls.continue_now {
            let id = run_id.clone();
            out.push(
                fv_button("factory-continue-now", "Continue now", true, true, hx)
                    .tooltip(tip("Continue the agent now instead of waiting for the reset"))
                    .on_click(
                        cx.listener(move |ws, _, window, cx| ws.factory_continue_now(&id, window, cx)),
                    )
                    .into_any_element(),
            );
        }
        if controls.menu() {
            out.push(self.render_factory_run_menu(pane, key, e, controls, hx, cx));
        }
        out
    }

    /// An idea's **Restack**: rebase its items onto the ones below and push
    /// them ([`HarnessWorkspace::factory_restack`]). Disabled, saying why,
    /// while a run of its task is running or a Restack already is.
    fn render_factory_restack(
        &self,
        e: &BoardEntry,
        items: &[&BoardEntry],
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let why = if self.factory_restacking(&e.task_id) {
            Some("Restacking…")
        } else {
            self.factory_restack_blocked(&e.task_id, &e.task_slug)
        };
        let button = fv_button("factory-restack", "Restack", false, why.is_none(), hx);
        if let Some(why) = why {
            return button.tooltip(tip(why)).into_any_element();
        }
        let items: Vec<(u32, Option<String>, String)> = items
            .iter()
            .filter_map(|i| Some((i.run.item?, pr_url(self.factory_entry_blueprint(i), &i.run), i.run.id.clone())))
            .collect();
        let task_id = e.task_id.clone();
        button
            .tooltip(tip(
                "Rebase each item onto the one below (onto the default branch once the PR below merged) and push it",
            ))
            .on_click(cx.listener(move |ws, _, window, cx| {
                ws.factory_restack(&task_id, items.clone(), window, cx)
            }))
            .into_any_element()
    }

    /// **Mark as done**'s confirm under the run header, while it asks about
    /// run `e` ([`RunPane::mark_done_asking`]): [`MARK_DONE_QUESTION`]
    /// with **Cancel** and **Mark as done**, drawn as the Workflows page
    /// asks before a Delete.
    fn render_mark_done_question(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if pane.mark_done_asking.as_deref() != Some(e.run.id.as_str()) {
            return None;
        }
        let cancel_key = key.clone();
        let cancel = move |ws: &mut Self, cx: &mut Context<Self>| {
            if let Some(pane) = ws.run_pane_mut(&cancel_key) {
                pane.mark_done_asking = None;
            }
            cx.notify();
        };
        let id = e.run.id.clone();
        let key = key.clone();
        Some(
            div()
                .id("factory-mark-done-question")
                .role(gpui::Role::Alert)
                .aria_label(MARK_DONE_QUESTION)
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .bg(tint(hx.amber, 0.10))
                .border_b_1()
                .border_color(hx.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(hx.tx0)
                        .child(MARK_DONE_QUESTION),
                )
                .child(
                    fv_button("factory-mark-done-cancel", "Cancel", false, true, hx)
                        .on_click(cx.listener(move |ws, _, _, cx| cancel(ws, cx))),
                )
                .child(
                    fv_button("factory-mark-done-yes", "Mark as done", true, true, hx).on_click(
                        cx.listener(move |ws, _, window, cx| {
                            // Only while the question is still up.
                            let asked = ws
                                .run_pane_mut(&key)
                                .and_then(|p| p.mark_done_asking.take());
                            if asked.as_deref() == Some(id.as_str()) {
                                ws.factory_mark_done(&id, window, cx);
                            }
                            cx.notify();
                        }),
                    ),
                )
                .into_any_element(),
        )
    }

    /// The run header's **⋯** and, while it is open, its menu under it:
    /// **Retry stage**, **Stop run** and **Mark as done**, each while
    /// `controls` has it. A
    /// press outside the menu, or on an item, closes it; the button toggles
    /// it. Drawn the way the Ports panel's sort menus are.
    fn render_factory_run_menu(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        controls: HeaderControls,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Only called while the menu has an item; a flag left set from
        // before is cleared on the next sync.
        let open = pane.menu_open && controls.menu();
        let button = fv_button("factory-run-menu", "⋯", false, true, hx)
            .aria_label("More run actions")
            .aria_expanded(open)
            .when(open, |d| d.bg(hx.surface2))
            // Capture phase: runs before the open menu's outside handler for
            // this same press, so that handler can leave it to the button.
            .capture_any_mouse_down(cx.listener({
                let key = key.clone();
                move |ws, ev: &MouseDownEvent, _, _| {
                    if let Some(pane) = ws.run_pane_mut(&key) {
                        pane.menu_press = Some(ev.position);
                    }
                }
            }))
            .on_click(cx.listener({
                let key = key.clone();
                move |ws, _, _, cx| {
                    if let Some(pane) = ws.run_pane_mut(&key) {
                        pane.menu_open = !pane.menu_open;
                        cx.notify();
                    }
                }
            }));
        let mut col = div().relative().flex_none().child(button);
        if !open {
            return col.into_any_element();
        }
        let item = |id: &'static str, label: &'static str, color: Rgba| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .px_2()
                .py_1()
                .rounded_md()
                .text_xs()
                .text_color(color)
                .cursor_pointer()
                // Over the list's `surface2`, which `surface_hover` equals.
                .hover(|d| d.bg(tint(hx.tx0, 0.08)))
                .child(label)
        };
        let mut list = div()
            .min_w(px(120.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .on_mouse_down_out(cx.listener({
                let key = key.clone();
                move |ws, ev: &MouseDownEvent, _, cx| {
                    if let Some(pane) = ws.run_pane_mut(&key)
                        && pane.menu_press.take() != Some(ev.position)
                    {
                        pane.menu_open = false;
                        cx.notify();
                    }
                }
            }));
        if controls.retry {
            let id = e.run.id.clone();
            let key = key.clone();
            let failed = matches!(e.run.state, RunState::Failed { .. });
            list = list.child(
                item("factory-menu-retry", "Retry stage", hx.tx0)
                    .when(failed, |d| d.tooltip(tip(RETRY_TIP)))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        if let Some(pane) = ws.run_pane_mut(&key) {
                            pane.menu_open = false;
                        }
                        ws.factory_retry(&id, window, cx);
                        cx.notify();
                    })),
            );
        }
        if controls.stop {
            let id = e.run.id.clone();
            let key = key.clone();
            list = list.child(item("factory-menu-stop", "Stop run", hx.red).on_click(cx.listener(
                move |ws, _, window, cx| {
                    if let Some(pane) = ws.run_pane_mut(&key) {
                        pane.menu_open = false;
                    }
                    ws.factory_stop(&id, window, cx);
                    cx.notify();
                },
            )));
        }
        if controls.mark_done {
            let id = e.run.id.clone();
            let key = key.clone();
            list = list.child(item("factory-menu-mark-done", "Mark as done", hx.tx0).on_click(
                cx.listener(move |ws, _, _, cx| {
                    if let Some(pane) = ws.run_pane_mut(&key) {
                        pane.menu_open = false;
                        pane.mark_done_asking = Some(id.clone());
                    }
                    cx.notify();
                }),
            ));
        }
        // Drawn over the graph instead of pushing it down, its top-right
        // under the button's bottom-right (above it when below doesn't fit).
        col = col.child(crate::workspace::dropdown(list, crate::workspace::DropAlign::Right));
        col.into_any_element()
    }

    /// The run's graph, under a `PIPELINE · 4 OF 5` line with **Show skip
    /// routes**: its routes painted on a canvas, a hover target with the
    /// route's `when` at the middle of each, loop labels, and a clickable
    /// box per stage. Scrolls sideways when it does not fit.
    #[allow(clippy::too_many_arguments)]
    fn render_factory_graph(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        bp: &Blueprint,
        geom: &GraphGeometry,
        task_kind: Option<&AgentKind>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = geom.scale();
        let size = geom.size();
        if pane.graph_reveal.get() {
            let open = pane.open_stage.as_deref();
            let open_box = geom.boxes.iter().find(|(stage, _)| Some(stage.as_str()) == open);
            let pane_w = pane.graph_scroll.bounds().size.width;
            // Not laid out yet: the next frame tries again.
            if pane_w > px(0.0) {
                pane.graph_reveal.set(false);
                if let Some((_, b)) = open_box {
                    let offset = pane.graph_scroll.offset();
                    let content = size.width + px(2.0 * GRAPH_PAD);
                    let x = reveal_offset(
                        f32::from(offset.x),
                        f32::from(b.origin.x) + GRAPH_PAD,
                        f32::from(b.size.width),
                        f32::from(pane_w),
                        f32::from(content),
                    );
                    pane.graph_scroll.set_offset(gpui::point(px(x), offset.y));
                }
            }
        }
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
            let label = edge.label.clone()?;
            let at = edge.label_origin(s);
            Some(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .text_size(px(11.0 * s))
                    .line_height(px(14.0 * s))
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
            // An agent stage wears its own agent's icon, as its tab does,
            // with the agent's name in the tooltip; the app's own stages,
            // none.
            let foreman = bp.stage(stage).is_some_and(|st| bp.is_foreman(st));
            let kind = task_kind
                .filter(|_| !foreman)
                .map(|task_kind| stage_agent_named(bp, stage, task_kind));
            let icon = kind.as_ref().map(|kind| stage_icon("factory", stage, kind, s));
            let aria = match &kind {
                Some(kind) => format!("{stage} stage, {}", agent_display(kind)),
                None => format!("{stage} stage"),
            };
            // An agent stage's tooltip also says a double-click goes to its
            // terminal.
            let about = stage_about(bp, stage).map(|text| match &kind {
                Some(_) => format!("{text}\nDouble-click to open its terminal."),
                None => text,
            });
            let breathing = mark == StageMark::Current(CurrentTone::Running);
            let breath = border_breath_opacity(self.anim_secs());
            let edge = if breathing { tint(hx.accent, breath) } else { edge };
            // The open stage keeps its state colour (a done stage stays
            // green) and gets a ring around it, never the accent, so being
            // chosen doesn't look like running and still reads at a glance.
            let open = pane.open_stage.as_deref() == Some(stage.as_str());
            let current = matches!(mark, StageMark::Current(_));
            let (edge, fill) = open_stage_colors(open, edge, fill, hx.surface2);
            let click = stage.clone();
            let click_key = key.clone();
            let look = BoxLook {
                edge,
                fill,
                thick: current,
                dashed: false,
                name_color: if mark == StageMark::NotReached {
                    hx.tx2
                } else {
                    hx.tx0
                },
                line: (stage_status(&e.run, stage, now_secs()), status_color),
                icon,
                aria,
                selected: open,
                hover: (!open).then_some(hx.surface),
            };
            let mut shadows = Vec::new();
            if breathing {
                shadows.push(gpui::BoxShadow {
                    color: tint(hx.accent, GLOW_ALPHA * (breath - BORDER_BREATH_DIM)).into(),
                    offset: gpui::point(px(0.0), px(0.0)),
                    blur_radius: px(10.0 * s),
                    spread_radius: px(0.0),
                    inset: false,
                });
            }
            if open {
                // The selection ring: a solid band just outside the edge, in
                // the text colour, so it shows on every state colour.
                shadows.push(gpui::BoxShadow {
                    color: tint(hx.tx0, SELECTED_RING_ALPHA).into(),
                    offset: gpui::point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(SELECTED_RING_W * s),
                    inset: false,
                });
            }
            stage_box(format!("factory-stage-{stage}"), stage, *b, s, look)
                .when(!shadows.is_empty(), |d| d.shadow(shadows))
                .when_some(about, |d, text| d.tooltip(tip(text)))
                .on_click(cx.listener(move |ws, ev: &gpui::ClickEvent, window, cx| {
                    if ev.click_count() >= 2 {
                        ws.open_factory_stage_terminal(&click_key, &click, window, cx);
                    } else {
                        ws.open_factory_stage(&click_key, &click, cx);
                    }
                }))
        });
        // `PIPELINE · 4 OF 5`, and the toggle for the skip routes the run
        // did not take.
        let skips = pane.show_skip_routes;
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(GRAPH_PAD))
            .pt_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child(pipeline_label(bp, &e.run)),
            )
            .child(
                quiet_button("factory-skip-routes", "Show skip routes", true, skips, hx)
                    .aria_toggled(toggled(skips))
                    .on_click(cx.listener({
                        let key = key.clone();
                        move |ws, _, _, cx| {
                            if let Some(pane) = ws.run_pane_mut(&key) {
                                pane.show_skip_routes = !pane.show_skip_routes;
                                cx.notify();
                            }
                        }
                    })),
            );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .child(heading)
            .child(
                div()
                    .id("factory-graph")
                    .flex_none()
                    .w_full()
                    .overflow_x_scroll()
                    .track_scroll(&pane.graph_scroll)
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
                    ),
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
    fn a_short_request_shows_whole() {
        assert_eq!(
            request_preview("  Fix the login\nbutton\n"),
            ("Fix the login\nbutton".to_string(), false)
        );
        assert_eq!(request_preview("a\nb"), ("a\nb".to_string(), false));
    }

    #[test]
    fn a_request_past_two_lines_shows_its_first_two() {
        assert_eq!(request_preview("a\nb\nc"), ("a\nb".to_string(), true));
        assert_eq!(request_preview("a\nb\nc\nd"), ("a\nb".to_string(), true));
        assert_eq!(
            request_preview("Title\n\nBody"),
            ("Title".to_string(), true),
            "no blank second line"
        );
    }

    #[test]
    fn one_long_paragraph_is_cut() {
        let long = "word ".repeat(100);
        let (shown, longer) = request_preview(&long);
        assert!(longer);
        assert!(shown.ends_with('…'));
        assert!(shown.chars().count() <= REQUEST_CHARS + 1, "the cut and its ellipsis");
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
