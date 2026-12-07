//! The Factory view's run rendering: a run's header with its pill, controls
//! and ⋯ menu, the restack and Mark as done prompts, and the graph under
//! them. It also holds the helpers that decide what the header shows.

use ::factory::{Blueprint, Run, RunState, StallCause, layout};

use super::super::*;
use super::factory_graph::{
    BoxLook, GraphGeometry, GraphStyle, graph_geometry, hide_untaken_skips, paint_edges, repeat_badge, stage_box,
    stage_icon, with_loose_stages,
};
use super::factory_list::{group_color, group_label};
use super::factory_record::quiet_button;
use super::factory_view::{
    GRAPH_PAD, MARK_DONE_QUESTION, RETRY_TIP, RunPane, RunPaneKey, WorkflowSource, board_entry, fv_button, graph_width,
    now_secs, open_stage_colors, request_preview, reveal_offset, start_run_blocked, task_tab_graph_width,
    workflow_note,
};
use super::rail::factory_list_in_panel;
use super::toggled;
use crate::workspace::factory::{run_stage, stage_agent_named, workflow_named};
use crate::workspace::factory_board::{
    BoardEntry, CurrentTone, EntryWorkflow, StageMark, display_stamp, fix_cap, fix_rounds_tip, group_of,
    idea_duration, idea_items, idea_state_text, local_offset_secs, permissions_label, pr_url, progress_label,
    run_edge_label, stage_about, stage_attempts, stage_mark, stage_status, workflow_display_name, RISK_HIGH,
};
use crate::workspace::factory_load::graph_layout;

/// The running stage box's glow alpha at the peak of its breath.
const GLOW_ALPHA: f32 = 0.35;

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
        // Full size always: a graph wider than its pane scrolls sideways.
        let geom = graph_geometry(&l, &path, px(self.factory_graph_width(key, window)), GraphStyle::RUN, |edge| {
            run_edge_label(bp, Some(&e.run), &l.tucked, edge)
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
            // The tooltip starts with the name and status line whole (the
            // box may cut them), and an agent stage's also says a
            // double-click goes to its terminal.
            let status = stage_status(&e.run, stage, now_secs());
            let head = match &status {
                Some(line) => format!("{stage}\n{line}"),
                None => stage.clone(),
            };
            let about = match stage_about(bp, stage) {
                Some(text) => format!("{head}\n\n{text}"),
                None => head,
            };
            let about = match &kind {
                Some(_) => format!("{about}\nDouble-click to open its terminal."),
                None => about,
            };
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
                            .children(boxes)
                            .children(badges),
                    ),
            )
            .into_any_element()
    }
}
