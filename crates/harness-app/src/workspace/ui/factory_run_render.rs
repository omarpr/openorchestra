//! The Factory view's run rendering: a run's header with its pill, controls
//! and ⋯ menu, the restack and Mark as done prompts, and the graph under
//! them. It also holds the helpers that decide what the header shows.

use ::factory::{Blueprint, Run, RunState, StallCause, layout};

use super::super::*;
use super::factory_graph::{
    BoxLook, GraphGeometry, GraphStyle, graph_geometry, hide_untaken_skips, paint_edges, rail_rows, repeat_badge,
    repeat_pill, stage_box, stage_icon, with_loose_stages,
};
use super::factory_list::{group_color, group_label};
use super::factory_record::{is_cut, measure_child, quiet_button};
use super::factory_view::{
    GRAPH_PAD, MARK_DONE_QUESTION, RETRY_TIP, RunPane, RunPaneKey, WorkflowSource, board_entry, fv_button, graph_width,
    now_secs, open_stage_colors, request_line, reveal_offset, start_run_blocked, task_tab_graph_width,
    workflow_note,
};
use super::rail::factory_list_in_panel;
use super::toggled;
use crate::workspace::factory::{run_stage, stage_agent_named, workflow_named};
use crate::workspace::factory_board::{
    BoardEntry, CurrentTone, EntryWorkflow, StageMark, display_stamp, fix_cap, fix_rounds_tip, group_of,
    idea_duration, idea_items, idea_state_text, local_offset_secs, permissions_label, pr_url, progress_label,
    run_edge_label, saved_report, stage_about, stage_attempts, stage_mark, stage_status, time_chip,
    workflow_display_name, PROOF_DONE, RISK_HIGH,
};
use crate::workspace::factory_load::graph_layout;

/// The running stage box's glow alpha at the peak of its breath.
const GLOW_ALPHA: f32 = 0.35;

/// The height a run's whole request takes in its header before it scrolls:
/// about twelve lines.
const REQUEST_EXPANDED_MAX_H: f32 = 240.0;
/// A line of the run header's request while it shows on one line.
const REQUEST_LINE_H: f32 = 20.0;
/// The run header's chips' text size.
const CHIP_TEXT_PX: f32 = 11.5;
/// The least height of a run's record: on a short pane it gives way down
/// to this, then the header and graph above it scroll.
const RECORD_MIN_H: f32 = 120.0;
/// The open stage's ring in a run's graph: its width (before scaling) and
/// how strongly it shows the text colour.
const SELECTED_RING_W: f32 = 2.0;
const SELECTED_RING_ALPHA: f32 = 0.85;

/// The header's state pill of a run marked done by hand.
const MARKED_DONE_PILL: &str = "Done · marked by you";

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

/// The run header's state pill: `Running · implement`, `Paused ·
/// implement`, `Needs approval · spec`, `Needs you · implement`, `Failed ·
/// implement`, `Stopped · implement`, `Queued · implement`, `Done ·
/// handoff`; `Done · marked by you` for a run marked done by hand.
pub(super) fn state_pill(run: &Run) -> String {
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
pub(super) fn header_pill(run: &Run, items: usize) -> String {
    if run.state == RunState::Completed && run.marked_done_at.is_some() {
        return state_pill(run);
    }
    idea_state_text(run, items).unwrap_or_else(|| state_pill(run))
}

/// Which of the run header's controls a run's state takes (before whether
/// this instance may act on it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct HeaderControls {
    /// While its agent is idle (see [`StageFacts::agent_idle`]), and the
    /// stage runs and is not paused and its attempt has a tab, or the run
    /// stalled because its agent went quiet without a result and that tab
    /// is still open.
    pub(super) nudge: bool,
    /// While the stage runs, is not paused, its attempt has a tab and its
    /// agent can take Escape (see [`StageFacts::pause_ready`]).
    pub(super) pause: bool,
    /// While paused.
    pub(super) resume: bool,
    /// **Continue now**: while it waits out its agent's usage limit.
    pub(super) continue_now: bool,
    /// The ⋯ menu's **Retry stage**: while it needs you or failed.
    pub(super) retry: bool,
    /// The ⋯ menu's **Stop run**: while active.
    pub(super) stop: bool,
    /// The ⋯ menu's **Mark as done**: until the run completed, except on a
    /// split idea ([`mark_done_offered`]).
    pub(super) mark_done: bool,
}

impl HeaderControls {
    /// The ⋯ menu has an item.
    pub(super) fn menu(&self) -> bool {
        self.retry || self.stop || self.mark_done
    }
}

/// Whether run `run`, an idea with `items` items when it was split, offers
/// **Mark as done**: running, waiting on you, failed (stopped too), limited,
/// queued or held. Not once completed, nor on an idea split into items,
/// stopped or not: its items carry the work, and each has its own.
pub(super) fn mark_done_offered(run: &Run, items: usize) -> bool {
    items == 0 && !matches!(run.state, RunState::Completed | RunState::Split { .. })
}

/// What the workspace knows of a run's current attempt beyond its run.json,
/// for [`header_controls`].
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StageFacts {
    /// The attempt's tab is open in the task's member pane.
    pub(super) tab_open: bool,
    /// Its agent has reported and no answer is being typed into it, so a
    /// Pause's Escape lands on the agent: never on a folder-trust prompt
    /// (which it would exit) or on an answer's line (which it could wipe).
    pub(super) pause_ready: bool,
    /// Its agent's signal is idle ([`super::super::factory::nudge_ready`]):
    /// a waiting one sits at a prompt or menu, where a Nudge's line could
    /// pick an option.
    pub(super) agent_idle: bool,
}

/// Whether the run header shows its ⋯ menu for `run`: this instance moves
/// it on (`acts`: it drives the task's newest run, or a split idea) and the
/// menu has an item.
pub(super) fn menu_offered(run: &Run, acts: bool) -> bool {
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

pub(super) fn header_controls(run: &Run, facts: StageFacts) -> HeaderControls {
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
pub(super) fn pipeline_label(bp: &Blueprint, run: &Run) -> String {
    match progress_label(bp, run).rsplit_once(" · ") {
        Some((_, count)) => format!("PIPELINE · {}", count.to_uppercase()),
        None => "PIPELINE".to_string(),
    }
}

/// The least pane width ([`HarnessWorkspace::factory_graph_width`]) the
/// List view takes: below it the pane draws Graph view.
pub(super) const LIST_MIN_W: f32 = 640.0;
/// The List view's rail of stages: its width, a row's height, how far a
/// fix stage's row is indented under its parent's, and a row's state dot.
const RAIL_W: f32 = 264.0;
const RAIL_ROW_H: f32 = 32.0;
const RAIL_TUCK_INDENT: f32 = 24.0;
const RAIL_DOT: f32 = 14.0;

/// The view a run pane `width` wide draws, for the saved choice `pref`:
/// Graph when List does not fit ([`LIST_MIN_W`]). The choice is kept for
/// when the pane widens.
pub(super) fn shown_stage_view(pref: StageView, width: f32) -> StageView {
    if width < LIST_MIN_W { StageView::Graph } else { pref }
}

/// A stage's colours by its state in the run (`mark`), for its graph box
/// and its row in the List view: its edge (the state colour), its box's
/// fill and its status line's colour.
fn stage_colors(mark: StageMark, hx: &HarnessTheme) -> (Rgba, Rgba, Rgba) {
    match mark {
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
    }
}

/// The agent that runs `stage` of `bp` in a task whose agent is
/// `task_kind`; none for the app's own (foreman) stages.
fn stage_agent(bp: &Blueprint, stage: &str, task_kind: Option<&AgentKind>) -> Option<AgentKind> {
    let foreman = bp.stage(stage).is_some_and(|st| bp.is_foreman(st));
    task_kind
        .filter(|_| !foreman)
        .map(|task_kind| stage_agent_named(bp, stage, task_kind))
}

/// A stage's box or row label for assistive tech: `implement stage,
/// Claude Code`, or `triage stage` for one the app runs.
fn stage_aria(stage: &str, kind: Option<&AgentKind>) -> String {
    match kind {
        Some(kind) => format!("{stage} stage, {}", agent_display(kind)),
        None => format!("{stage} stage"),
    }
}

/// A stage's tooltip on its box and its row: the name and status line
/// whole (the box may cut them), what the stage does, and for an agent's
/// stage (`agent`) that a double-click goes to its terminal.
pub(super) fn stage_tip(bp: &Blueprint, stage: &str, status: Option<&str>, agent: bool) -> String {
    let head = match status {
        Some(line) => format!("{stage}\n{line}"),
        None => stage.to_string(),
    };
    let about = match stage_about(bp, stage) {
        Some(text) => format!("{head}\n\n{text}"),
        None => head,
    };
    if agent {
        format!("{about}\nDouble-click to open its terminal.")
    } else {
        about
    }
}

/// The stage `step` rows on from `from` in the rail's row order (`order`):
/// ↑ (`down` false) and ↓ (true). None past either end, or when `from` is
/// not a row.
pub(super) fn rail_step<'a>(order: &'a [String], from: &str, down: bool) -> Option<&'a String> {
    let at = order.iter().position(|s| s == from)?;
    let to = if down { at.checked_add(1)? } else { at.checked_sub(1)? };
    order.get(to)
}

impl HarnessWorkspace {
    pub(super) fn render_factory_empty(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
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
        // Fix stages tucked under the stage they fix, before the skips go:
        // a fix loop's routes stay in their column, so none is a skip.
        let mut l = graph_layout(&mut pane.graph_layout.borrow_mut(), bp, &e.run, |reruns| {
            let mut l = with_loose_stages(
                layout(bp, reruns),
                e.run.attempts.iter().map(|a| a.stage.as_str()),
            );
            ::factory::tuck_fix_stages(&mut l);
            l
        });
        let path = e.run.path();
        if !pane.show_skip_routes {
            hide_untaken_skips(&mut l, &path);
        }
        let width = self.factory_graph_width(key, window);
        let list_fits = width >= LIST_MIN_W;
        let view = shown_stage_view(self.prefs.factory_stage_view, width);
        // Drawn in the other view than last frame (switched, or the pane
        // grew past or shrank under the List view's least width): reveal
        // the open stage in it.
        if pane.shown_view.replace(Some(view)) != Some(view) {
            pane.stage_reveal.set(true);
        }
        // The open stage's controls, while the run waits on it: pinned
        // under the record so they are on screen however long the review
        // and the attempts above them are.
        let footer =
            self.render_factory_footer(pane, key, e, f32::from(window.viewport_size().height), hx, cx);
        let has_footer = footer.is_some();
        let header = self.render_factory_header(pane, key, e, note, hx, cx);
        let mut top_items = div()
            .flex()
            .flex_col()
            .flex_none()
            .child(header)
            // Near the top, so the owner sees it whatever the record shows.
            .children(self.render_skill_card(pane, key, e, hx, cx))
            .children(self.render_mark_done_question(pane, key, e, hx, cx));
        let rail = match view {
            StageView::Graph => {
                // Full size always: a graph wider than its pane scrolls
                // sideways.
                let geom = graph_geometry(&l, &path, px(width), GraphStyle::RUN, |edge| {
                    run_edge_label(bp, Some(&e.run), &l.tucked, edge)
                });
                let content = geom.size().width + px(2.0 * GRAPH_PAD);
                top_items = top_items
                    .child(self.render_factory_graph(pane, key, e, bp, &geom, px(width), task_kind.as_ref(), list_fits, hx, cx))
                    .children(
                        (content > px(width + 2.0 * GRAPH_PAD))
                            .then(|| graph_scroll_bar(&pane.graph_scroll, content, hx)),
                    );
                None
            }
            StageView::List => Some(self.render_stage_rail(pane, key, e, bp, &l, task_kind.as_ref(), hx, cx)),
        };
        // The graph is scrolled to the open stage once its pane has a width
        // (see `render_factory_graph`); on the view's first frame it has
        // none yet, so ask for the next one. The rail reveals at once.
        if pane.stage_reveal.get() {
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
            .child(top_items);
        let record = div()
            .id("factory-record")
            .track_scroll(&pane.record_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(RECORD_MIN_H))
            .overflow_y_scroll()
            // In List view the header's own rule is above it, and the
            // record fills its box from outside the flow (see the List arm
            // below).
            .when(rail.is_none(), |d| d.border_t_1().border_color(hx.border))
            .when(rail.is_some(), |d| d.absolute().inset_0())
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
            });
        let footer = footer.map(|controls| {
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
        });
        let page = div().flex().flex_col().size_full().min_h_0().child(top);
        match rail {
            None => page.child(record).children(footer).into_any_element(),
            // The rail on the left, the record and the footer under it on
            // the right. The row's least height is the record's least and
            // the footer's, so the block above gives way first, as in
            // Graph view. The rail and the record are placed outside the
            // flow (absolute, filling their boxes): taffy counts a child's
            // whole content toward its row's least height, scroll box or
            // not, so in the flow a tall record or rail grew the row past
            // the pane, squeezing the header to nothing and pushing the
            // footer off screen.
            Some(rail) => page
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().relative().flex_none().w(px(RAIL_W)).child(rail))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(div().relative().flex_1().min_h(px(RECORD_MIN_H)).child(record))
                                .children(footer),
                        ),
                )
                .into_any_element(),
        }
    }

    /// The chosen run's header: its task name with its colour and a pill of
    /// its state, **Open task** and the run's controls; chips of its repo,
    /// workflow, start and duration, permissions and verify words; its
    /// request on one line (whole, in place, after **Show all**); and
    /// `note` under them.
    fn render_factory_header(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        note: Option<&'static str>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let line = request_line(&e.run.request);
        // Cut when its one line would wrap at the pane's width, as the last
        // frame laid it out: a probe of no height under the line holds the
        // same text, wrapping. Until it is measured it counts as cut, so the
        // whole request is always in reach.
        let height_key = gpui::SharedString::from("request");
        let cut = pane
            .cut_heights
            .borrow()
            .get(&height_key)
            .is_none_or(|h| is_cut(Some(*h), REQUEST_LINE_H));
        let toggle = (cut || pane.request_expanded).then(|| {
            let label = if pane.request_expanded { "Show less" } else { "Show all" };
            let accent = hx.accent;
            div()
                .id("factory-request-toggle")
                .role(gpui::Role::Button)
                .aria_label(label)
                .aria_expanded(pane.request_expanded)
                .flex_none()
                .text_xs()
                .line_height(px(REQUEST_LINE_H))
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
        // `Request`, the request, Show all; none for a run with no request.
        let request_row = (!line.is_empty()).then(|| {
            let (text, toggle) = if pane.request_expanded {
                let id = gpui::SharedString::from("factory-request");
                // A long request scrolls in place, so the graph and Show
                // less stay on screen.
                let text = super::factory_record::contain_scroll(div().id(id.clone()), &pane.scroll(&id))
                    .flex_1()
                    .min_w_0()
                    .max_h(px(REQUEST_EXPANDED_MAX_H))
                    .overflow_y_scroll()
                    .text_sm()
                    .line_height(px(REQUEST_LINE_H))
                    .text_color(hx.tx1)
                    .child(e.run.request.trim().to_string())
                    .into_any_element();
                (text, toggle)
            } else {
                // The probe is as wide as the line and Show all together,
                // so drawing Show all never changes whether the line is
                // cut: the same width always gives the same row.
                let probe = measure_child(
                    div().h(px(0.0)).overflow_hidden(),
                    &pane.cut_heights,
                    height_key,
                    REQUEST_LINE_H,
                    cut,
                )
                .child(div().flex_none().child(line.clone()));
                let text = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .line_height(px(REQUEST_LINE_H))
                    .text_color(hx.tx1)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .min_w_0()
                            .child(div().flex_1().min_w_0().truncate().child(line))
                            .children(toggle),
                    )
                    .child(probe)
                    .into_any_element();
                (text, None)
            };
            div()
                .flex()
                .items_start()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11.0))
                        .line_height(px(REQUEST_LINE_H))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx2)
                        .child("Request"),
                )
                .child(text)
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
        // Chips, wrapping on a narrow pane: repo, workflow, `Dec 6, 4:52pm ·
        // 12h 15m`, the level the run's own copy of the workflow was started
        // at, then the run's verify words (`risk low`, `proof ✓`) as its row
        // shows them after its PR state. The task is the title.
        let chip = |id: &str, text: String, color: Rgba| {
            div()
                .id(gpui::SharedString::from(format!("factory-header-chip-{id}")))
                .flex_none()
                .px_1p5()
                .py(px(1.0))
                .rounded_md()
                .bg(hx.surface)
                .text_size(px(CHIP_TEXT_PX))
                .text_color(color)
                .child(text)
        };
        let duration = idea_duration(&e.run, &items, now);
        let permissions = match &e.workflow {
            EntryWorkflow::Own(bp) => Some(permissions_label(bp.permissions)),
            _ => None,
        };
        // `risk high` in the warning colour, `proof ✓` in green.
        let words = e
            .verify_words
            .iter()
            .copied()
            .filter(|_| e.run.state == RunState::Completed)
            .map(|w| {
                let color = match w {
                    RISK_HIGH => hx.amber,
                    PROOF_DONE => hx.green,
                    _ => hx.tx1,
                };
                chip(w, w.to_string(), color)
            });
        let chips = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(chip("repo", e.repo.clone(), hx.tx1))
            .child(chip("workflow", workflow_display_name(&e.run.blueprint).to_string(), hx.tx1))
            .child(chip("time", time_chip(&started, duration.as_deref()), hx.tx1))
            .children(permissions.map(|level| {
                chip("permissions", level.to_string(), hx.tx1).tooltip(tip(format!("{level} permissions")))
            }))
            .children(words);
        let read_report = saved_report(self.factory_entry_blueprint(e), &e.run).map(|report| {
            let tip_text = format!("Open {}", report.path);
            let title = format!("{} · {}", e.task_name, report.file_name);
            fv_button("factory-read-report", "Read report", true, true, hx)
                .tooltip(tip(tip_text))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    // Read the saved report file when it sits under openOrchestra's
                    // reports folder; fall back to the stored run output if moved.
                    let reports_root = ws.data_dir.join("reports");
                    let from_disk = std::fs::canonicalize(&reports_root)
                        .ok()
                        .and_then(|root| {
                            let target = std::fs::canonicalize(&report.path).ok()?;
                            if !target.starts_with(&root) {
                                return None;
                            }
                            let mut file = os_compat::fs::open_regular(&target).ok()?;
                            if file.metadata().ok()?.len() > 2 * 1024 * 1024 {
                                return None;
                            }
                            let mut text = String::new();
                            std::io::Read::read_to_string(&mut file, &mut text).ok()?;
                            Some(text)
                        });
                    let text = from_disk
                        .or_else(|| report.content.clone())
                        .unwrap_or_else(|| format!("Report file: `{}`", report.path));
                    ws.open_factory_reader(title.clone(), text.clone(), &text, window, cx);
                }))
        });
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
                            .children(read_report)
                            .children(open_task)
                            .children(self.render_factory_run_controls(pane, key, e, hx, cx)),
                    ),
            )
            .child(chips)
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
        width: Pixels,
        task_kind: Option<&AgentKind>,
        list_fits: bool,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = geom.scale();
        let size = geom.size();
        if pane.stage_reveal.get() {
            let open = pane.open_stage.as_deref();
            let open_box = geom.boxes.iter().find(|(stage, _)| Some(stage.as_str()) == open);
            // The pane's width this frame (`width` and the graph's margin):
            // its bounds are the last frame's, which are stale when the
            // graph comes back from the List view at another width.
            let pane_w = width + px(2.0 * GRAPH_PAD);
            // Not laid out yet: the next frame tries again.
            if pane.graph_scroll.bounds().size.width > px(0.0) {
                pane.stage_reveal.set(false);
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
        // A fix loop's `when` is in its pill's tooltip instead.
        let targets = geom.edges.iter().enumerate().filter(|(_, edge)| !edge.pill).filter_map(|(i, edge)| {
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
        // A loop's label beside its arc; a fix loop's cap on a pill beside
        // its route back, with the rounds and the route's `when` in its
        // tooltip.
        let labels = geom.edges.iter().enumerate().filter_map(|(i, edge)| {
            let label = edge.label.clone()?;
            let at = edge.label_at?;
            let color = if edge.taken { hx.green } else { hx.tx2 };
            if !edge.pill {
                return Some(
                    div()
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .text_size(px(11.0 * s))
                        .line_height(px(14.0 * s))
                        .text_color(color)
                        .child(label)
                        .into_any_element(),
                );
            }
            let cap = fix_cap(bp, Some(&e.run), &edge.from);
            Some(
                div()
                    .id(gpui::SharedString::from(format!("factory-fix-cap-{i}")))
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .h(px(16.0 * s))
                    .px(px(6.0 * s))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(hx.border2)
                    .bg(hx.surface)
                    .text_size(px(11.0 * s))
                    .line_height(px(14.0 * s))
                    .text_color(color)
                    .when_some(cap, |d, cap| d.tooltip(tip(fix_rounds_tip(cap, edge.when.as_deref()))))
                    .child(label)
                    .into_any_element(),
            )
        });
        let mut badges = Vec::new();
        let boxes: Vec<_> = geom.boxes.iter().map(|(stage, b)| {
            let mark = stage_mark(&e.run, stage);
            let (edge, fill, status_color) = stage_colors(mark, hx);
            // An agent stage wears its own agent's icon, as its tab does,
            // with the agent's name in the tooltip; the app's own stages,
            // none.
            let kind = stage_agent(bp, stage, task_kind);
            let icon = kind.as_ref().map(|kind| stage_icon("factory", stage, kind, s));
            let aria = stage_aria(stage, kind.as_ref());
            // A stage run more than once wears a `×N` badge, edged in its
            // state's colour.
            let attempts = stage_attempts(&e.run, stage);
            if attempts > 1 {
                badges.push(repeat_badge(
                    format!("factory-stage-badge-{stage}"),
                    *b,
                    s,
                    attempts,
                    edge,
                    hx.surface,
                    hx.tx1,
                ));
            }
            let status = stage_status(&e.run, stage, now_secs());
            let about = stage_tip(bp, stage, status.as_deref(), kind.is_some());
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
                name_px: GraphStyle::RUN.name_px,
                line: status.map(|line| (line, status_color)),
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
                .tooltip(tip(about))
                .on_click(cx.listener(move |ws, ev: &gpui::ClickEvent, window, cx| {
                    if ev.click_count() >= 2 {
                        ws.open_factory_stage_terminal(&click_key, &click, window, cx);
                    } else {
                        ws.open_factory_stage(&click_key, &click, cx);
                    }
                }))
        }).collect();
        // `PIPELINE · 4 OF 5`, then the toggle for the skip routes the run
        // did not take and the Graph | List switch.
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
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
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
                    )
                    .child(self.render_stage_view_switch(pane, StageView::Graph, list_fits, hx, cx)),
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
                            .children(boxes)
                            .children(badges),
                    ),
            )
            .into_any_element()
    }

    /// The `Graph | List` switch, in the PIPELINE heading of the view
    /// `shown`. The choice is app-wide and saved. On a pane too narrow for
    /// List (`list_fits` false) List is disabled and Graph shows, the saved
    /// choice kept.
    fn render_stage_view_switch(
        &self,
        pane: &RunPane,
        shown: StageView,
        list_fits: bool,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .p(px(1.0))
            .rounded_md()
            .bg(hx.surface);
        for (view, label) in [(StageView::Graph, "Graph"), (StageView::List, "List")] {
            let selected = shown == view;
            let disabled = view == StageView::List && !list_fits;
            let tooltip = match view {
                StageView::List if disabled => Some("Needs a wider pane"),
                StageView::List => Some("Show the stages as a list beside the record"),
                StageView::Graph => None,
            };
            let (hover, text) = (hx.surface_hover, hx.tx0);
            // Both segments take focus while enabled, so focus stays on the
            // switch when Enter picks the other one; List is skipped while
            // the pane is too narrow for it.
            let focus = (!disabled).then(|| {
                pane.view_focus
                    .borrow_mut()
                    .entry(label)
                    .or_insert_with(|| cx.focus_handle().tab_stop(true))
                    .clone()
            });
            row = row.child(
                div()
                    .id(gpui::SharedString::from(format!("factory-stage-view-{}", label.to_lowercase())))
                    .role(gpui::Role::Button)
                    .aria_label(label)
                    .aria_toggled(toggled(selected))
                    .when_some(focus, |d, focus| {
                        d.track_focus(&focus).focus_visible(move |d| d.bg(hover).text_color(text))
                    })
                    .flex()
                    .items_center()
                    .h(px(18.0))
                    .px_1p5()
                    .rounded_md()
                    .text_xs()
                    .when(selected, |d| d.bg(hx.surface2).text_color(hx.tx0))
                    .when(disabled, |d| d.text_color(hx.tx2))
                    // The segment shown is a no-op: a click on Graph while
                    // the pane is too narrow keeps List saved.
                    .when(!selected && !disabled, |d| {
                        d.text_color(hx.tx1)
                            .cursor_pointer()
                            .hover(move |h| h.bg(hover).text_color(text))
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                if ws.prefs.factory_stage_view != view {
                                    ws.prefs.factory_stage_view = view;
                                    ws.save_prefs(cx);
                                }
                                cx.notify();
                            }))
                    })
                    .when_some(tooltip, |d, t| d.tooltip(tip(t)))
                    .child(label),
            );
        }
        row
    }

    /// The List view's rail: `PIPELINE · 4 OF 5` and the switch, then a
    /// row per stage of layout `l` (fix stages tucked) in [`rail_rows`]'
    /// order, each with its state dot, name, `×N` badge and status line.
    /// Rows open their stage on a click and its terminal on a double-click
    /// as the graph's boxes do, and ↑ and ↓ open the stage above or below
    /// the focused row and move the focus with it. Scrolled to the open
    /// stage when it was just chosen.
    #[allow(clippy::too_many_arguments)]
    fn render_stage_rail(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        bp: &Blueprint,
        l: &::factory::Layout,
        task_kind: Option<&AgentKind>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = rail_rows(l);
        let open = pane.open_stage.as_deref();
        // Scrolled this frame, with this frame's row bounds: nothing to wait
        // for, unlike the graph.
        if pane.stage_reveal.replace(false)
            && let Some(ix) = rows.iter().position(|(stage, _)| Some(stage.as_str()) == open)
        {
            pane.rail_scroll.scroll_to_item(ix);
        }
        let now = now_secs();
        let breath = border_breath_opacity(self.anim_secs());
        let items: Vec<AnyElement> = rows
            .iter()
            .map(|(stage, tucked)| {
                let mark = stage_mark(&e.run, stage);
                let (edge, _, status_color) = stage_colors(mark, hx);
                let kind = stage_agent(bp, stage, task_kind);
                let status = stage_status(&e.run, stage, now);
                let about = stage_tip(bp, stage, status.as_deref(), kind.is_some());
                let is_open = open == Some(stage.as_str());
                let waiting = mark == StageMark::Current(CurrentTone::Waiting);
                // Paused breathes too, as its box does.
                let breathing = mark == StageMark::Current(CurrentTone::Running);
                let focus = pane
                    .rail_focus
                    .borrow_mut()
                    .entry(stage.clone())
                    .or_insert_with(|| cx.focus_handle().tab_stop(true))
                    .clone();
                let dot = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(RAIL_DOT))
                    .rounded_full();
                let dot = match mark {
                    StageMark::NotReached => dot.border_1().border_color(edge),
                    StageMark::Visited => dot
                        .bg(edge)
                        .text_size(px(10.0))
                        .line_height(px(RAIL_DOT))
                        .text_color(hx.bg0)
                        .child("✓"),
                    StageMark::Current(_) => dot.bg(edge).when(breathing, |d| {
                        d.shadow(vec![gpui::BoxShadow {
                            color: tint(hx.accent, GLOW_ALPHA * (breath - BORDER_BREATH_DIM)).into(),
                            offset: gpui::point(px(0.0), px(0.0)),
                            blur_radius: px(8.0),
                            spread_radius: px(0.0),
                            inset: false,
                        }])
                    }),
                };
                let attempts = stage_attempts(&e.run, stage);
                let badge = (attempts > 1).then(|| {
                    repeat_pill(format!("factory-rail-badge-{stage}"), 1.0, attempts, edge, hx.surface, hx.tx1)
                });
                let status_color = if mark == StageMark::Visited { hx.tx2 } else { status_color };
                let click = stage.clone();
                let click_key = key.clone();
                // A click does not focus a tracked element in GPUI: focus the
                // row by hand so Up and Down step from it.
                let click_focus = focus.clone();
                let hover = hx.surface_hover;
                div()
                    .id(gpui::SharedString::from(format!("factory-rail-{stage}")))
                    .role(gpui::Role::Button)
                    .aria_label(stage_aria(stage, kind.as_ref()))
                    .aria_selected(is_open)
                    .track_focus(&focus)
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(RAIL_ROW_H))
                    .pl(px(12.0 + if *tucked { RAIL_TUCK_INDENT } else { 0.0 }))
                    .pr_3()
                    .cursor_pointer()
                    .when(waiting, |d| d.bg(tint(hx.amber, 0.08)))
                    .when(is_open, |d| d.bg(hx.surface))
                    .when(!is_open, |d| d.hover(move |h| h.bg(hover)))
                    .focus_visible(move |d| d.bg(hover))
                    // The open row's bar on its left edge.
                    .when(is_open, |d| {
                        d.child(div().absolute().left_0().top_0().bottom_0().w(px(2.0)).bg(hx.tx0))
                    })
                    .when(*tucked, |d| {
                        d.child(div().flex_none().text_size(px(12.0)).text_color(hx.tx2).child("↻"))
                    })
                    .child(dot)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(if mark == StageMark::NotReached { hx.tx2 } else { hx.tx0 })
                            .child(stage.clone()),
                    )
                    .children(badge)
                    .children(status.map(|line| {
                        div()
                            .flex_none()
                            .ml_auto()
                            .pl_2()
                            .text_size(px(11.0))
                            .text_color(status_color)
                            .child(line)
                    }))
                    .tooltip(tip(about))
                    .on_click(cx.listener(move |ws, ev: &gpui::ClickEvent, window, cx| {
                        if ev.click_count() >= 2 {
                            ws.open_factory_stage_terminal(&click_key, &click, window, cx);
                        } else {
                            ws.open_factory_stage(&click_key, &click, cx);
                            window.focus(&click_focus, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        let order: Vec<String> = rows.into_iter().map(|(stage, _)| stage).collect();
        let step_key = key.clone();
        // It fills the fixed-width box the List arm of the run pane puts
        // it in, outside the flow (see there).
        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(hx.bg1)
            .border_r_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .pt_2()
                    .pb_1p5()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx2)
                            .child(pipeline_label(bp, &e.run)),
                    )
                    // List shows only where it fits.
                    .child(self.render_stage_view_switch(pane, StageView::List, true, hx, cx)),
            )
            .child(
                div()
                    .id("factory-rail")
                    .role(gpui::Role::List)
                    .aria_label("Stages")
                    .track_scroll(&pane.rail_scroll)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb_2()
                    // ↑ and ↓ from a focused row open the stage above or
                    // below it, as the Review panel's file list does, and
                    // take the focus there.
                    .on_key_down(cx.listener(move |ws, ev: &gpui::KeyDownEvent, window, cx| {
                        let k = &ev.keystroke;
                        let down = match k.key.as_str() {
                            "down" => true,
                            "up" => false,
                            _ => return,
                        };
                        if k.modifiers.modified() {
                            return;
                        }
                        let Some(pane) = ws.run_pane(&step_key) else {
                            return;
                        };
                        let focused = pane
                            .rail_focus
                            .borrow()
                            .iter()
                            .find(|(_, f)| f.is_focused(window))
                            .map(|(stage, _)| stage.clone());
                        let Some(from) = focused else {
                            return;
                        };
                        cx.stop_propagation();
                        let Some(to) = rail_step(&order, &from, down).cloned() else {
                            return;
                        };
                        let next = pane.rail_focus.borrow().get(&to).cloned();
                        ws.open_factory_stage(&step_key, &to, cx);
                        if let Some(next) = next {
                            window.focus(&next, cx);
                        }
                    }))
                    .children(items),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_under_the_least_width_draws_graph_and_keeps_the_choice() {
        assert_eq!(shown_stage_view(StageView::List, LIST_MIN_W), StageView::List);
        assert_eq!(shown_stage_view(StageView::List, 1200.0), StageView::List);
        assert_eq!(shown_stage_view(StageView::List, LIST_MIN_W - 1.0), StageView::Graph);
        assert_eq!(shown_stage_view(StageView::Graph, 1200.0), StageView::Graph);
        assert_eq!(shown_stage_view(StageView::Graph, 300.0), StageView::Graph);
    }

    #[test]
    fn up_and_down_step_through_the_rail_and_stop_at_its_ends() {
        let order: Vec<String> = ["triage", "self_review", "code_review_fixes", "verify"]
            .into_iter()
            .map(String::from)
            .collect();
        let step = |from: &str, down: bool| rail_step(&order, from, down).map(String::as_str);
        assert_eq!(step("self_review", true), Some("code_review_fixes"));
        assert_eq!(step("code_review_fixes", true), Some("verify"));
        assert_eq!(step("code_review_fixes", false), Some("self_review"));
        assert_eq!(step("triage", false), None);
        assert_eq!(step("verify", true), None);
        assert_eq!(step("gone", true), None);
    }

    #[test]
    fn a_stage_tooltip_starts_with_its_name_and_status() {
        let bp = Blueprint::builtin();
        let about = stage_about(&bp, "triage").expect("the built-in triage has its text");
        assert_eq!(
            stage_tip(&bp, "triage", Some("8m"), true),
            format!("triage\n8m\n\n{about}\nDouble-click to open its terminal.")
        );
        assert_eq!(stage_tip(&bp, "triage", None, false), format!("triage\n\n{about}"));
        assert_eq!(stage_tip(&bp, "nowhere", None, false), "nowhere");
    }
}
