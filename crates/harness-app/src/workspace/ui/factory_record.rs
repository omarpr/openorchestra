//! The stage record under a run's graph in the Factory view, in cards: for
//! the stage awaiting approval, what to review and its open questions to
//! answer; the open stage's attempts, newest first, with their times,
//! corrections, nudges, outcome and exchanges, each attempt's prompt,
//! inputs and result as tabs over one panel of formatted text, and its
//! terminal tab; and, for the stage the run stopped at, the controls that
//! move it on.

use ::factory::{Blueprint, RunState, StageAttempt};

use super::super::*;
use super::factory_reader::expand_button;
use super::factory_view::{
    Expand, RETRY_TIP, ReviewAnswers, RunPane, RunPaneKey, attempt_open, board_entry, default_tab, fv_button,
    next_tab, now_secs, pane_mut, worker_label,
};
use crate::workspace::factory::{
    ShownProof, gotchas_added, proof_is_current, record_skill, run_stage, run_verify_outcome, shown_proof,
    skill_store, triage_answer,
};
use crate::workspace::factory_board::{
    Activity, BoardEntry, CoverageRow, PlanChoice, RowAction, SplitSummary, activity, activity_text, awaits_plan_review,
    attempt_counts, attempt_outcome, attempt_times, display_stamp, inputs_markdown, inputs_text, link_opens,
    local_offset_secs, pr_url, quiet_count, result_fields, result_markdown, result_text, stage_about,
};

/// The lines a tab's panel shows at least before it scrolls, in a short
/// window.
const EXPANDED_MAX_LINES: usize = 10;
/// The share of the window's height a tab's panel grows to before it
/// scrolls.
const PANEL_WINDOW_SHARE: f32 = 0.6;
/// A tab's panel's padding (each side).
const PANEL_PAD: f32 = 10.0;
/// The height of an attempt's tab strip.
const TAB_H: f32 = 28.0;
/// The lines a review value shows before it scrolls.
const REVIEW_MAX_LINES: usize = 12;
/// A line of the panels' text, as tall as the editor's line they replaced.
const EDITOR_LINE_H: f32 = 22.0;
/// The lines the pinned footer's feedback box grows to before its text
/// scrolls (it starts at 2).
pub(super) const NOTE_MAX_LINES: u32 = 5;
/// The lines the pinned footer's answer box starts at and grows to before
/// its text scrolls: an agent's question often wants more than a line.
pub(super) const ANSWER_LINES: (u32, u32) = (3, 8);
/// What the open questions' heading says to do.
const QUESTIONS_HINT: &str =
    "Each starts on its recommendation. Keep it, pick another or write your own. A changed answer goes back to the stage with Send answers.";
/// The most lines of a question or a hold's reason the footer shows before
/// it scrolls, in a tall window ([`footer_text_max_h`]).
const FOOTER_TEXT_MAX_LINES: usize = 12;
/// The fewest it shows, however short the window.
const FOOTER_TEXT_MIN_LINES: usize = 4;
/// The share of the window's height the question or reason takes at most:
/// the footer never shrinks, so the record above keeps the rest.
const FOOTER_TEXT_WINDOW_SHARE: f32 = 0.2;
/// A line of the footer's question or hold reason.
const FOOTER_TEXT_LINE_H: f32 = 20.0;
/// How tall the footer's question or hold reason grows before it scrolls,
/// in a window `viewport_h` tall: [`FOOTER_TEXT_MAX_LINES`] lines, or a
/// [`FOOTER_TEXT_WINDOW_SHARE`] of the window when that is less, but never
/// under [`FOOTER_TEXT_MIN_LINES`] lines.
pub(super) fn footer_text_max_h(viewport_h: f32) -> f32 {
    let most = FOOTER_TEXT_MAX_LINES as f32 * FOOTER_TEXT_LINE_H;
    let least = FOOTER_TEXT_MIN_LINES as f32 * FOOTER_TEXT_LINE_H;
    (viewport_h * FOOTER_TEXT_WINDOW_SHARE).min(most).max(least)
}

/// A value box's padding and border around its text.
const VALUE_BOX_CHROME_H: f32 = 10.0;
/// The panels' text size: the record's `text_xs`.
const RECORD_TEXT_PX: f32 = 12.0;
/// A line of a Result grid row's value, about the record's paragraphs' own
/// (1.3 rem); every line of the value is this tall, so the cut is exact.
const RESULT_LINE_H: f32 = 20.0;
/// The lines a Result grid row's value shows before it is cut, with
/// **Show all** under it.
const RESULT_CUT_LINES: f32 = 3.0;
/// The width of a Result grid's column of names.
const RESULT_LABEL_W: f32 = 76.0;
/// The hint under the footer's answer and feedback boxes, as in the
/// Workflows chat.
const REPLY_HINT: &str = "Enter sends · Shift+Enter for a new line";
/// The disabled Approve's tooltip while an answer is not the recommendation.
const CHANGED_ANSWER_TIP: &str = "You changed an answer. Send it so the spec takes it in.";

/// The side of a proof image's thumbnail in the verify record.
const PROOF_THUMB: f32 = 96.0;

/// What the chosen run's latest Done verify attempt found, read for its
/// stage's record when the view syncs (never while drawing): the proof
/// files that passed the checks, the merge-risk report as formatted text,
/// the verification skill and the gotchas the app added to it.
pub(super) struct VerifyRecord {
    pub(super) run_id: String,
    /// The verify attempt shown, by index into the run's attempts.
    pub(super) index: usize,
    pub(super) proof: Vec<ShownProof>,
    /// `None` when the verify gave no report.
    pub(super) report: Option<Entity<markdown::Markdown>>,
    /// The skill's path, and whether it is the one openOrchestra keeps
    /// (which **Discard skill** moves aside); `None` when none is saved.
    pub(super) skill: Option<(std::path::PathBuf, bool)>,
    /// The repo key the kept skill is stored under.
    pub(super) key: Option<String>,
    pub(super) gotchas: Vec<String>,
}

/// What a tab's panel leaves of the record's visible height, so there is
/// always record outside it to scroll the record with the pointer over.
const RECORD_MARGIN: f32 = 48.0;

/// The most a tab's panel grows to before it scrolls: [`PANEL_WINDOW_SHARE`]
/// of the window's height `viewport_h`, but no more than the record's
/// visible height `record_h` less [`RECORD_MARGIN`] (the record sits under
/// the header and graph, and in a split a task's Factory tab is shorter
/// still), and never less than [`EXPANDED_MAX_LINES`] lines. `record_h` is
/// the last frame's: `None` (or zero) before the record was laid out.
pub(super) fn panel_max_h(record_h: Option<f32>, viewport_h: f32) -> f32 {
    let lines = EXPANDED_MAX_LINES as f32 * EDITOR_LINE_H + 2.0 * PANEL_PAD + 2.0;
    let mut most = viewport_h * PANEL_WINDOW_SHARE;
    if let Some(record_h) = record_h.filter(|h| *h > 0.0) {
        most = most.min(record_h - RECORD_MARGIN);
    }
    most.max(lines)
}

/// Whether a scroll box keeps a wheel event to itself: only one that can
/// still move the wheel's way. `before_y` is its offset before the event
/// (gpui offsets run from 0 at the top to `-max_offset_y` at the bottom),
/// `delta_y` the wheel's (positive scrolls toward the top) and
/// `max_offset_y` how far it scrolls. One that fits, or that is already at
/// its end that way, leaves the wheel to the page around it. Less than half
/// a pixel of room counts as none.
pub(super) fn keeps_wheel(before_y: f32, delta_y: f32, max_offset_y: f32) -> bool {
    if max_offset_y <= 0.0 || delta_y == 0.0 {
        return false;
    }
    // Several wheel events can land between two layouts, and gpui only
    // clamps the offset at layout: read it where it will be drawn.
    let before_y = before_y.clamp(-max_offset_y, 0.0);
    let room = if delta_y > 0.0 { -before_y } else { before_y + max_offset_y };
    room >= 0.5
}

/// Scroll box `el`, its scroll kept in `handle`: a wheel over it scrolls it
/// and not the page it sits in, while it can move the wheel's way
/// ([`keeps_wheel`]). Once it is at its end, or when it fits, the wheel
/// scrolls the page around it.
///
/// gpui scrolls every scroll box under the pointer by the whole wheel, inner
/// and outer alike, and none stops the event. A box's own scroll runs before
/// its `on_scroll` listeners (they are registered first, and the bubble phase
/// runs listeners last-registered first), and both before those of the boxes
/// around it, so stopping the event here lets the box scroll and keeps the
/// page still. By then the box's offset already holds this event's delta
/// (unclamped until the next layout), so for a trackpad its offset before
/// the event is that less the delta, worked out the way gpui works it out
/// for a box that scrolls only up and down. For a mouse wheel the offset
/// after the event stands in for it (see the listener): a notch that would
/// run past the end goes to the page, the box still scrolling to its end. `occlude()` would block the wheel too, but also
/// every click and hover behind the box.
pub(super) fn contain_scroll(el: gpui::Stateful<gpui::Div>, handle: &gpui::ScrollHandle) -> gpui::Stateful<gpui::Div> {
    let kept = handle.clone();
    el.track_scroll(handle).on_scroll(move |event, window, cx| {
        let delta = event.delta.pixel_delta(window.line_height());
        let delta_y = f32::from(if delta.y == px(0.0) { delta.x } else { delta.y });
        // A trackpad's delta is in pixels, the same as gpui added. A mouse
        // wheel's is in lines, which gpui turned into pixels with the box's
        // own line height, unknown here: take the offset after the event,
        // past the end once the box is at its end.
        let after_y = f32::from(kept.offset().y);
        let before_y = if event.delta.precise() { after_y - delta_y } else { after_y };
        if keeps_wheel(before_y, delta_y, f32::from(kept.max_offset().y)) {
            cx.stop_propagation();
        }
    })
}

/// The label of part `part`'s tab.
pub(super) fn part_label(part: Expand) -> &'static str {
    match part {
        Expand::Prompt => "Prompt",
        Expand::Inputs => "Inputs",
        Expand::Result => "Result",
    }
}

/// The reader's title for `part` of `stage`'s attempt `attempt` (its number
/// within the stage), or, with no attempt, for review output `part`.
pub(super) fn reader_title(stage: &str, attempt: Option<u32>, part: &str) -> String {
    match attempt {
        Some(n) => format!("{stage} · attempt {n} · {part}"),
        None => format!("{stage} · {part}"),
    }
}

/// Whether formatted text `source` gets an **Expand** to the reader: any
/// with something in it.
pub(super) fn reader_opens(source: &str) -> bool {
    !source.trim().is_empty()
}

/// A bordered box `id` for review value `markdown`, tall enough for `lines`
/// lines before it scrolls, its scroll kept in `scroll`.
fn value_box(
    id: impl Into<gpui::SharedString>,
    markdown: &Entity<markdown::Markdown>,
    lines: usize,
    scroll: &gpui::ScrollHandle,
    hx: &HarnessTheme,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    contain_scroll(div().id(id.into()), scroll)
        .max_h(px(lines as f32 * EDITOR_LINE_H + VALUE_BOX_CHROME_H))
        .overflow_y_scroll()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg0)
        .text_xs()
        .child(record_markdown(markdown, hx, cx))
}

/// The record's look for formatted text: the review overview's
/// [`markdown_style`](crate::markdown_preview::markdown_style) at the
/// record's size, with small headings, lines kept as they were written, and
/// code in the theme's mono face.
pub(super) fn record_markdown_style(hx: &HarnessTheme, cx: &App) -> markdown::MarkdownStyle {
    let mut style = crate::markdown_preview::markdown_style(hx, cx);
    style.base_text_style.font_size = px(RECORD_TEXT_PX).into();
    style.inline_code.color = Some(hx.tx1.into());
    style.inline_code.font_size = Some(px(RECORD_TEXT_PX).into());
    style.code_block.text.font_family = Some(hx.font_mono.into());
    style.code_block.text.font_size = Some(px(RECORD_TEXT_PX).into());
    style.code_block.padding.left = Some(px(6.0).into());
    style.code_block.padding.right = Some(px(6.0).into());
    style.code_block.padding.top = Some(px(4.0).into());
    style.code_block.padding.bottom = Some(px(4.0).into());
    style.code_block.corner_radii.top_left = Some(px(4.0).into());
    style.code_block.corner_radii.top_right = Some(px(4.0).into());
    style.code_block.corner_radii.bottom_left = Some(px(4.0).into());
    style.code_block.corner_radii.bottom_right = Some(px(4.0).into());
    style.code_block.background = Some(hx.bg1.into());
    // A prompt's or an answer's line breaks are the writer's: keep them.
    style.soft_break_as_hard_break = true;
    style.paragraph_spacing = px(6.0);
    // The renderer's own headings are 1.875 rem and down; the record's stay
    // near its text.
    let heading = |size: f32| {
        Some(gpui::TextStyleRefinement {
            color: Some(hx.tx0.into()),
            font_weight: Some(gpui::FontWeight::SEMIBOLD),
            font_size: Some(px(size).into()),
            ..Default::default()
        })
    };
    style.heading.margin.top = Some(px(8.0).into());
    style.heading.margin.bottom = Some(px(4.0).into());
    style.heading_level_styles = Some(markdown::HeadingLevelStyles {
        h1: heading(15.0),
        h2: heading(14.0),
        h3: heading(13.0),
        h4: heading(12.0),
        h5: heading(12.0),
        h6: heading(12.0),
    });
    style
}

/// `markdown` drawn in the record's look. A link clicked in it opens only
/// when it is a web page ([`link_opens`]); any other is left alone.
pub(super) fn record_markdown(
    markdown: &Entity<markdown::Markdown>,
    hx: &HarnessTheme,
    cx: &App,
) -> markdown::MarkdownElement {
    markdown::MarkdownElement::new(markdown.clone(), record_markdown_style(hx, cx)).on_url_click(
        |url, _, cx| {
            if link_opens(&url) {
                cx.open_url(&url);
            }
        },
    )
}

/// A Result grid row's value `markdown`: the record's look with every line
/// [`RESULT_LINE_H`] tall and no margins between paragraphs and list items
/// (the renderer's `height_is_multiple_of_line_height`), so a value's
/// height is a whole number of lines and the three-line cut falls between
/// two of them.
fn result_value_markdown(
    markdown: &Entity<markdown::Markdown>,
    hx: &HarnessTheme,
    cx: &App,
) -> markdown::MarkdownElement {
    let mut style = record_markdown_style(hx, cx);
    style.base_text_style.line_height = px(RESULT_LINE_H).into();
    style.paragraph_line_height = px(RESULT_LINE_H).into();
    style.height_is_multiple_of_line_height = true;
    markdown::MarkdownElement::new(markdown.clone(), style).on_url_click(|url, _, cx| {
        if link_opens(&url) {
            cx.open_url(&url);
        }
    })
}

/// A Result grid row's name for people: the output's name with its
/// underscores as spaces and its first letter capitalised,
/// `open_questions` as `Open questions`.
pub(super) fn result_label(name: &str) -> String {
    let name = name.replace('_', " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name,
    }
}

/// Whether a box whose content would stand `natural` px tall whole (`None`:
/// not laid out yet) is cut at `limit` px. Half a pixel of rounding is let
/// through, so a box of exactly the limit is not cut.
pub(super) fn is_cut(natural: Option<f32>, limit: f32) -> bool {
    natural.is_some_and(|h| h > limit + 0.5)
}

/// `el`, a plain box around one child that never shrinks, keeping that
/// child's height in `heights` under `key` each time it is laid out: the
/// height it takes whole, cut or not. When that cuts it at `limit`
/// ([`is_cut`]) where this frame drew it as `cut`, or the other way round
/// (the first frame, the text arriving or the pane narrowing), one more
/// frame is drawn to add or drop its **Show all**.
pub(super) fn measure_child(
    el: gpui::Div,
    heights: &std::rc::Rc<std::cell::RefCell<HashMap<gpui::SharedString, f32>>>,
    key: gpui::SharedString,
    limit: f32,
    cut: bool,
) -> gpui::Div {
    let heights = heights.clone();
    el.on_children_prepainted(move |bounds, window, _| {
        let Some(child) = bounds.first() else {
            return;
        };
        let h = f32::from(child.size.height);
        heights.borrow_mut().insert(key.clone(), h);
        if is_cut(Some(h), limit) != cut {
            window.request_animation_frame();
        }
    })
}

/// Whether an input method is composing in `editor` (it has marked text):
/// Enter then finishes the composition and sends nothing.
fn composing(editor: &Entity<Editor>, window: &mut Window, cx: &mut App) -> bool {
    editor
        .update(cx, |e, cx| gpui::EntityInputHandler::marked_text_range(e, window, cx))
        .is_some()
}

/// Reply box `input` around `editor` (a box of several lines): Enter (the
/// root's `menu::Confirm`, which an editor of a few lines leaves to it)
/// calls `send`, which sends only while the box's button is enabled, and
/// never while an input method is composing ([`composing`]); Shift+Enter
/// starts a new line. Enter is taken either way, so it never reaches
/// anything behind the box.
fn reply_keys(
    input: gpui::Stateful<gpui::Div>,
    editor: &Entity<Editor>,
    cx: &mut Context<HarnessWorkspace>,
    send: impl Fn(&mut HarnessWorkspace, &mut Window, &mut Context<HarnessWorkspace>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let (typed, composed) = (editor.clone(), editor.clone());
    input
        .on_action(cx.listener(move |ws, _: &::menu::Confirm, window, cx| {
            if !composing(&composed, window, cx) {
                send(ws, window, cx);
            }
        }))
        .on_key_down(cx.listener(move |_, ev: &gpui::KeyDownEvent, window, cx| {
            let m = ev.keystroke.modifiers;
            if ev.keystroke.key == "enter" && m.shift && !(m.control || m.alt || m.platform || m.function) {
                cx.stop_propagation();
                typed.update(cx, |e, cx| e.newline(&editor::actions::Newline, window, cx));
            }
        }))
}

/// Formatted text of markdown `text`, for a panel or a review value. It
/// needs no window.
pub(super) fn new_markdown(text: &str, cx: &mut App) -> Entity<markdown::Markdown> {
    let text = gpui::SharedString::from(text.to_string());
    cx.new(|cx| markdown::Markdown::new(text, None, None, cx))
}

/// Bring `markdown`'s text to `text` when it differs, keeping any selection
/// in it otherwise.
pub(super) fn refresh_markdown(markdown: &Entity<markdown::Markdown>, text: &str, cx: &mut App) {
    if markdown.read(cx).source().as_ref() != text {
        let text = gpui::SharedString::from(text.to_string());
        markdown.update(cx, |m, cx| m.reset(text, cx));
    }
}

/// A quiet **Copy** `id` that puts `text` on the clipboard: the formatted
/// text can be selected, but ⌘C does not reach it.
pub(super) fn copy_button(
    id: impl Into<gpui::SharedString>,
    text: String,
    hx: &HarnessTheme,
    cx: &mut Context<HarnessWorkspace>,
) -> gpui::Stateful<gpui::Div> {
    quiet_button(id, "Copy", true, false, hx)
        .tooltip(tip("Copy this text"))
        .on_click(cx.listener(move |ws, _, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
            ws.set_note("copied".to_string());
            cx.notify();
        }))
}

/// A plan's coverage as a table in a value box (review item `i`): each
/// requirement and the items that deliver it, a requirement no item of
/// the plan delivers in the warning colour. Its scroll is kept in `scroll`.
fn coverage_table(
    i: usize,
    rows: &[CoverageRow],
    scroll: &gpui::ScrollHandle,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    let cell = |text: String, color: Rgba| div().text_xs().text_color(color).child(text);
    let head = div()
        .flex()
        .gap_3()
        .pb_0p5()
        .border_b_1()
        .border_color(hx.border)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(cell("Requirement".into(), hx.tx2).flex_1().min_w_0())
        .child(cell("Items".into(), hx.tx2).flex_none());
    let body = rows.iter().map(|row| {
        let color = if row.covered { hx.tx1 } else { hx.amber };
        div()
            .flex()
            .gap_3()
            .child(cell(row.requirement.clone(), color).flex_1().min_w_0())
            .child(cell(row.items.clone(), color).flex_none())
    });
    contain_scroll(div().id(coverage_id(i)), scroll)
        .flex()
        .flex_col()
        .gap_0p5()
        .max_h(px(REVIEW_MAX_LINES as f32 * EDITOR_LINE_H + VALUE_BOX_CHROME_H))
        .overflow_y_scroll()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg0)
        .child(head)
        .children(body)
}

/// The box above a plan of several items on its card: how many pull
/// requests it builds as, why (when the plan said) and how to keep one.
fn split_summary_box(summary: &SplitSummary, hx: &HarnessTheme) -> AnyElement {
    div()
        .id("factory-review-split")
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(hx.accent)
        .bg(hx.bg0)
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx0)
                .child(summary.title.clone()),
        )
        .children(
            summary
                .reason
                .clone()
                .map(|reason| div().text_xs().text_color(hx.tx0).child(reason)),
        )
        .child(div().text_xs().text_color(hx.tx1).child(summary.note.clone()))
        .into_any_element()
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

/// The element id of review item `i`'s coverage table.
fn coverage_id(i: usize) -> gpui::SharedString {
    gpui::SharedString::from(format!("factory-review-coverage-{i}"))
}

/// The one panel `id` under an attempt's tabs, around the selected part's
/// `content`: darker than its card, and up to `max_h` tall
/// ([`panel_max_h`]) before the content scrolls, its scroll kept in
/// `scroll`.
fn tab_panel(
    id: impl Into<gpui::SharedString>,
    content: impl IntoElement,
    max_h: f32,
    scroll: &gpui::ScrollHandle,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    contain_scroll(div().id(id.into()), scroll)
        .max_h(px(max_h))
        .overflow_y_scroll()
        .p(px(PANEL_PAD))
        .rounded_lg()
        .border_1()
        .border_color(hx.border)
        .bg(hx.bg0)
        .text_xs()
        .child(content)
}

/// The formatted text of part `part` of attempt `index` of run `e`, for
/// its panel; the prompt is read from its kept copy (under `tasks_root`).
/// `None` when there is no such attempt.
fn part_text(
    tasks_root: &std::path::Path,
    bp: Option<&Blueprint>,
    e: &BoardEntry,
    index: usize,
    part: Expand,
) -> Option<String> {
    let a = e.run.attempts.get(index)?;
    Some(match part {
        Expand::Prompt => kept_prompt(&::factory::runs_dir(tasks_root, &e.task_slug), &e.run.id, a),
        Expand::Inputs => inputs_markdown(&e.run, index),
        Expand::Result => result_markdown(bp, &e.run, index),
    })
}

/// The selected part's panel content, `markdown`, kept current (inputs and a
/// result arrive as the run goes on; the prompt was read when its tab was
/// selected), and the plain text its Copy copies.
fn part_content(
    markdown: &Entity<markdown::Markdown>,
    part: Expand,
    bp: Option<&Blueprint>,
    run: &::factory::Run,
    index: usize,
    hx: &HarnessTheme,
    cx: &mut App,
) -> (AnyElement, String) {
    match part {
        Expand::Prompt => {}
        Expand::Inputs => refresh_markdown(markdown, &inputs_markdown(run, index), cx),
        Expand::Result => refresh_markdown(markdown, &result_markdown(bp, run, index), cx),
    }
    let raw = plain_part(run, index, part).unwrap_or_else(|| markdown.read(cx).source().to_string());
    (record_markdown(markdown, hx, cx).into_any_element(), raw)
}

/// The plain text of part `part` of attempt `index` of `run`, what its
/// Copy copies; `None` for the prompt, whose text is its formatted text's
/// own, and for no such attempt.
fn plain_part(run: &::factory::Run, index: usize, part: Expand) -> Option<String> {
    let a = run.attempts.get(index)?;
    match part {
        Expand::Prompt => None,
        Expand::Inputs => Some(inputs_text(a)),
        Expand::Result => Some(result_text(run, index)),
    }
}

impl HarnessWorkspace {
    /// The open stage's record for run `e`, drawn from `bp`, on a task of
    /// `task_kind`, an attempt's panel up to `panel_h` tall
    /// ([`panel_max_h`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_factory_record(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        bp: &Blueprint,
        task_kind: Option<&AgentKind>,
        panel_h: f32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(stage) = pane.open_stage.clone() else {
            return div()
                .p_3()
                .text_xs()
                .text_color(hx.tx2)
                .child("Click a stage to see its record")
                .into_any_element();
        };
        let run = &e.run;
        let approval = bp.stage(&stage).is_some_and(|s| run.needs_approval(s));
        let mut about = format!("· {}", worker_label(bp, &stage, task_kind));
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
        // The review is for the stage the run stopped at, while this
        // instance can act on it; its controls are pinned under the record
        // ([`Self::render_factory_footer`]).
        let reviewing = self.factory_stopped_action(e, &stage).is_some_and(|action| {
            matches!(run.state, RunState::AwaitingApproval { .. })
                && matches!(action, RowAction::Approve | RowAction::Review)
        });
        let review = reviewing
            .then(|| self.render_factory_review(pane, key, e, hx, cx))
            .flatten();
        // Its open questions lead: they are what the run waits on, and the
        // review's outputs under them are what they are about.
        let questions = pane
            .answers
            .as_ref()
            .filter(|a| reviewing && a.run_id() == run.id && !a.questions().is_empty())
            .map(|a| self.render_factory_questions(a, key, hx, cx));
        let rows: Vec<AnyElement> = indexes
            .iter()
            .map(|&i| self.render_factory_attempt(pane, key, e, i, indexes[0], panel_h, hx, cx))
            .collect();
        let attempts_card = (!rows.is_empty() || answer.is_some())
            .then(|| card(hx).gap_0().children(answer).children(rows));
        // The verify stage's record leads with what it found.
        let verify = pane
            .verify
            .as_ref()
            .filter(|v| v.run_id == run.id && bp.verify_stage() == Some(stage.as_str()))
            .map(|v| card(hx).child(self.render_verify_record(v, key, hx, cx)));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .p_3()
            .child(header)
            .children(questions.map(|q| card(hx).border_color(tint(hx.accent, 0.5)).child(q)))
            .children(review.map(|r| card(hx).child(r)))
            .children(verify)
            .children(attempts_card)
            .into_any_element()
    }

    /// What this instance can do about run `e` from stage `stage`'s record:
    /// its action, when `stage` is the stage the run stopped at and the
    /// action is not `None`. Any other stage has nothing to act on.
    fn factory_stopped_action(&self, e: &BoardEntry, stage: &str) -> Option<RowAction> {
        let action = self.factory_row_action(e);
        (action != RowAction::None && run_stage(&e.run) == stage).then_some(action)
    }

    /// The controls pinned under run pane `pane`'s record
    /// ([`Self::render_factory_controls`]), while its open stage is the one
    /// run `e` stopped at and this instance can act on it; `None` otherwise,
    /// and the record runs to the bottom.
    pub(super) fn render_factory_footer(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        viewport_h: f32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let stage = pane.open_stage.as_deref()?;
        let action = self.factory_stopped_action(e, stage)?;
        self.render_factory_controls(pane, key, e, action, viewport_h, hx, cx)
    }

    /// What the chosen run's latest verify found ([`VerifyRecord`]): each
    /// proof file's caption, an image's with a thumbnail, each opening the
    /// file; the merge-risk report; the verification skill's path, which
    /// opens it, with **Discard skill** for a kept one; and the gotchas
    /// added to it.
    fn render_verify_record(
        &self,
        v: &VerifyRecord,
        key: &RunPaneKey,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx2)
                .child(text)
        };
        let accent = hx.accent;
        let mut col = div().flex().flex_col().gap_2().min_w_0();
        if !v.proof.is_empty() {
            let mut tiles = div().flex().flex_wrap().gap_2();
            for (i, p) in v.proof.iter().enumerate() {
                // Gone, or perhaps replaced by a later verify's: its caption.
                let Some(path) = p.path.clone() else {
                    let mark = if p.video { "▶ " } else { "" };
                    tiles = tiles.child(
                        div()
                            .max_w(px(PROOF_THUMB * 2.0))
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(format!("{mark}{}", p.caption)),
                    );
                    continue;
                };
                let shown_path = path.display().to_string();
                let image = gpui::ImageSource::from(path.clone());
                let open = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| cx.open_with_system(&path);
                let tile = if p.video {
                    div()
                        .id(gpui::SharedString::from(format!("factory-verify-proof-{i}")))
                        .role(gpui::Role::Link)
                        .aria_label(format!("Open the video: {}", p.caption))
                        .max_w(px(PROOF_THUMB * 2.0))
                        .text_xs()
                        .text_color(hx.tx1)
                        .cursor_pointer()
                        .hover(move |d| d.text_color(accent))
                        .tooltip(tip(shown_path))
                        .on_click(open)
                        .child(format!("▶ {}", p.caption))
                } else {
                    div()
                        .id(gpui::SharedString::from(format!("factory-verify-proof-{i}")))
                        .role(gpui::Role::Link)
                        .aria_label(format!("Open the image: {}", p.caption))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .w(px(PROOF_THUMB))
                        .cursor_pointer()
                        .tooltip(tip(shown_path))
                        .on_click(open)
                        .child(
                            div()
                                .size(px(PROOF_THUMB))
                                .rounded_md()
                                .overflow_hidden()
                                .border_1()
                                .border_color(hx.border2)
                                .bg(hx.bg0)
                                .child(
                                    gpui::img(image)
                                        .size_full()
                                        .object_fit(gpui::ObjectFit::Cover),
                                ),
                        )
                        .child(div().text_xs().text_color(hx.tx1).child(p.caption.clone()))
                };
                tiles = tiles.child(tile);
            }
            col = col.child(label("Proof")).child(tiles);
        }
        if let Some(report) = &v.report {
            // At the record's text size, as the attempts' panels are: on its
            // own the report took the window's larger size.
            col = col
                .child(label("Merge risk"))
                .child(div().min_w_0().text_xs().child(record_markdown(report, hx, cx)));
        }
        if let Some((path, kept)) = &v.skill {
            let open_path = path.clone();
            let link = div()
                .id("factory-verify-skill")
                .role(gpui::Role::Link)
                .aria_label("Open the verification skill")
                .min_w_0()
                .truncate()
                .text_xs()
                .font_family(hx.font_mono)
                .text_color(hx.tx1)
                .cursor_pointer()
                .hover(move |d| d.text_color(accent))
                .tooltip(tip("Open the verification skill"))
                .on_click(move |_, _, cx| cx.open_with_system(&open_path))
                .child(path.display().to_string());
            let discard = v.key.clone().filter(|_| *kept).map(|repo_key| {
                let key = key.clone();
                fv_button("factory-verify-discard-skill", "Discard skill", false, true, hx)
                    .tooltip(tip("Move the kept skill aside; the next verify run drafts it again"))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        ws.factory_discard_skill(&repo_key, cx);
                        ws.sync_verify_record(&key, cx);
                    }))
            });
            col = col.child(label("Skill")).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(link)
                    .child(div().flex_1())
                    .children(discard),
            );
        }
        if !v.gotchas.is_empty() {
            col = col.child(label("Gotchas added")).children(
                v.gotchas
                    .iter()
                    .map(|g| div().pl_2().text_xs().text_color(hx.tx1).child(format!("• {g}"))),
            );
        }
        col.into_any_element()
    }

    /// Read what run pane `key`'s chosen run's latest Done verify attempt
    /// found into it ([`VerifyRecord`]): its proof checked in the run's worktree, the
    /// skill looked for, the report's formatted text kept (and its
    /// selection) while it is unchanged. Nothing for a run whose workflow
    /// has no verify stage, or that never finished one.
    pub(super) fn sync_verify_record(&mut self, key: &RunPaneKey, cx: &mut App) {
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let store = skill_store(&self.data_dir);
        let found = pane
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
            .and_then(|e| {
                let bp = self.factory_entry_blueprint(e)?;
                let stage = bp.verify_stage()?;
                let index = e.run.attempts.iter().rposition(|a| {
                    a.stage == stage && matches!(a.result, Some(::factory::StageResult::Done { .. }))
                })?;
                let outcome = run_verify_outcome(&e.run, bp)?;
                let worktree = self.factory_run_cwd(&e.run.id).or_else(|| {
                    let task = self.task_store.get(&e.task_id)?;
                    Some(task.members.first()?.path.clone())
                });
                let repo_key = self
                    .data
                    .repos
                    .iter()
                    .find(|r| r.name == e.repo)
                    .map(|r| ::factory::repo_key(&r.repo_root));
                let runs: Vec<&::factory::Run> = self
                    .factory_board
                    .iter()
                    .filter(|o| o.task_id == e.task_id)
                    .map(|o| &o.run)
                    .collect();
                let current = proof_is_current(&runs, &e.run, index, stage);
                let proof = worktree
                    .as_deref()
                    .map(|w| shown_proof(w, &outcome, current))
                    .unwrap_or_default();
                let skill = worktree
                    .as_deref()
                    .and_then(|w| record_skill(w, &store, repo_key.as_deref()));
                Some((
                    e.run.id.clone(),
                    index,
                    outcome.risk_report.trim().to_string(),
                    proof,
                    skill,
                    repo_key,
                    gotchas_added(&e.run.attempts[index]),
                ))
            });
        let Some((run_id, index, report, proof, skill, repo_key, gotchas)) = found else {
            if let Some(pane) = self.run_pane_mut(key) {
                pane.verify = None;
            }
            return;
        };
        let kept = self
            .run_pane(key)
            .and_then(|p| p.verify.as_ref())
            .filter(|v| v.run_id == run_id && v.index == index)
            .and_then(|v| v.report.clone());
        let report = (!report.is_empty()).then(|| match kept {
            Some(markdown) => {
                refresh_markdown(&markdown, &report, cx);
                markdown
            }
            None => new_markdown(&report, cx),
        });
        if let Some(pane) = self.run_pane_mut(key) {
            pane.verify = Some(VerifyRecord {
                run_id,
                index,
                proof,
                report,
                skill,
                key: repo_key,
                gotchas,
            });
        }
    }

    /// Attempt `index` of run `e`: a line of facts that toggles the rest, a
    /// strip of tabs with the selected one's panel under it, and its
    /// exchanges, while it is open ([`attempt_open`]). `newest` is the open
    /// stage's newest attempt, the first in its card, with no rule above it.
    /// The panel grows up to `panel_h` ([`panel_max_h`]).
    #[allow(clippy::too_many_arguments)]
    fn render_factory_attempt(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        index: usize,
        newest: usize,
        panel_h: f32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run = &e.run;
        let a = &run.attempts[index];
        let first = index == newest;
        let open = attempt_open(index, newest, pane.attempts_toggled.get(&index).copied());
        let (now, offset) = (now_secs(), local_offset_secs());
        let stamp = |s: &str| display_stamp(s, now, offset);
        let times = attempt_times(a, now, offset);
        let outcome = attempt_outcome(run, index);
        let label = format!("Attempt {}, {outcome}", a.attempt);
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
        let selected = pane.expanded.get(&index);
        let tab = |part: Expand, label: &'static str, cx: &mut Context<Self>| {
            let on = selected.is_some_and(|(p, _)| *p == part);
            let key = key.clone();
            part_tab(id(label), label, true, on, hx)
                .aria_selected(on)
                .on_click(
                    cx.listener(move |ws, _, _, cx| ws.toggle_factory_expand(&key, index, part, cx)),
                )
        };
        let prompt_tab = if e.kept_prompts.contains(&index) {
            tab(Expand::Prompt, part_label(Expand::Prompt), cx)
        } else {
            part_tab(id("prompt"), "prompt not kept", false, false, hx)
        };
        // The current attempt of a running run says what its agent is doing
        // (a spinner while it works) in place of its `running` outcome, so
        // the card says it once.
        let activity_chip = (index + 1 == run.attempts.len())
            .then(|| activity(run, self.factory_agent_watch(&run.id)))
            .flatten()
            .map(|act| {
                let color = match act {
                    Activity::Working | Activity::Starting => hx.accent,
                    Activity::Quiet(_) => hx.tx2,
                    Activity::Overdue(_) | Activity::Paused => hx.amber,
                };
                let spinning = matches!(act, Activity::Working | Activity::Starting);
                let spinner = spinning.then(|| {
                    spin_arc(hx.accent, tint(hx.accent, 0.3), 10.0, self.anim_secs()).flex_none()
                });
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
                    .text_color(color)
                    .children(spinner)
                    .children(glyph)
                    .child(activity_text(act))
            });
        let dot = || div().text_color(hx.tx2).child("·");
        let facts = div()
            .id(id("header"))
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_expanded(open)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .text_xs()
            .rounded_md()
            .cursor_pointer()
            .hover(|h| h.bg(hx.surface_hover))
            .on_click(cx.listener({
                let key = key.clone();
                move |ws, _, _, cx| ws.toggle_factory_attempt(&key, index, cx)
            }))
            .child(div().flex_none().w(px(10.0)).text_color(hx.tx2).child(if open {
                "▾"
            } else {
                "▸"
            }))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(format!("#{}", a.attempt)),
            )
            .child(div().text_color(hx.tx1).child(times))
            // Corrections and nudges only when there were some, highlighted.
            .children(attempt_counts(a.corrections, a.nudges).into_iter().map(|count| {
                div()
                    .flex()
                    .gap_2()
                    .child(dot())
                    .child(div().text_color(hx.tx1).child(count))
            }))
            .child(dot())
            .child(match activity_chip {
                Some(chip) => chip.into_any_element(),
                // One line: a failure's whole reason is in Result, and on the
                // header it ran past the card's edge.
                None => div()
                    .id(id("outcome"))
                    .min_w_0()
                    .truncate()
                    .text_color(outcome_color)
                    .tooltip(tip(outcome.clone()))
                    .child(outcome)
                    .into_any_element(),
            });
        let (panel, copy, expand) = match selected {
            Some((part, markdown)) => {
                let bp = self.factory_entry_blueprint(e);
                let (content, raw) = part_content(markdown, *part, bp, run, index, hx, cx);
                // A Done result with outputs reads as a grid of them; the
                // reader and Copy keep the whole text.
                let content = match result_fields(bp, run, index).filter(|f| *part == Expand::Result && !f.is_empty()) {
                    Some(fields) => self.render_result_grid(pane, key, index, fields, hx, cx),
                    None => content,
                };
                let expand = reader_opens(markdown.read(cx).source()).then(|| {
                    let title = reader_title(&a.stage, Some(a.attempt), part_label(*part));
                    let (run_id, part) = (run.id.clone(), *part);
                    // Read on the click, not on every frame.
                    let raw = move |ws: &Self, _: &App| {
                        board_entry(&ws.factory_board, &run_id).and_then(|e| plain_part(&e.run, index, part))
                    };
                    expand_button(id("expand"), title, markdown.clone(), raw, hx, cx)
                });
                let copy = copy_button(id("copy"), raw, hx, cx);
                // Keyed on the text's entity, made afresh for each tab picked,
                // so a new tab or run does not open at the old one's scroll.
                let panel_id = id(&format!("panel-{}", markdown.entity_id().as_u64()));
                let scroll = pane.scroll(&panel_id);
                let panel = tab_panel(panel_id, content, panel_h, &scroll, hx).mt_1();
                (Some(panel), Some(copy), expand)
            }
            None => (None, None, None),
        };
        let strip = div()
            .flex()
            .items_center()
            .min_w_0()
            .border_b_1()
            .border_color(hx.border)
            .child(prompt_tab)
            .child(tab(Expand::Inputs, part_label(Expand::Inputs), cx))
            .child(tab(Expand::Result, part_label(Expand::Result), cx))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_1()
                    .children(expand)
                    .children(copy)
                    .children(tab_button),
            );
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
            .when(open, |d| {
                d.child(strip)
                    .children(panel)
                    .children(exchanges)
                    .children(review_answers)
            })
            .into_any_element()
    }

    /// Attempt `index`'s Done result as a grid ([`result_fields`]): each
    /// output's name in a narrow column, its value beside it as formatted
    /// text. A value taller than [`RESULT_CUT_LINES`] lines is cut there,
    /// with **Show all** (then **Show less**) under it. Whether it is taller
    /// is the height it took whole in the last frame ([`measure_child`]),
    /// so lists, code blocks and wrapped lines count as they are drawn.
    fn render_result_grid(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        index: usize,
        fields: Vec<(String, String)>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let limit = RESULT_CUT_LINES * RESULT_LINE_H;
        let rows = fields.into_iter().map(|(name, value)| {
            let markdown = {
                let mut values = pane.result_values.borrow_mut();
                match values.get(&(index, name.clone())) {
                    Some(markdown) => {
                        refresh_markdown(markdown, &value, cx);
                        markdown.clone()
                    }
                    None => {
                        let markdown = new_markdown(&value, cx);
                        values.insert((index, name.clone()), markdown.clone());
                        markdown
                    }
                }
            };
            let field = (index, name.clone());
            let open = pane.result_open.contains(&field);
            let height_key = gpui::SharedString::from(format!("result-{index}-{name}"));
            let cut = is_cut(pane.cut_heights.borrow().get(&height_key).copied(), limit);
            let body = measure_child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .when(!open, |d| d.max_h(px(limit)).overflow_hidden()),
                &pane.cut_heights,
                height_key,
                limit,
                cut,
            )
            .child(div().flex_none().min_w_0().child(result_value_markdown(&markdown, hx, cx)));
            // Show less while it shows whole, whatever it measures then.
            let toggle = (cut || open).then(|| {
                let label = if open { "Show less" } else { "Show all" };
                let accent = hx.accent;
                let key = key.clone();
                div()
                    .id(gpui::SharedString::from(format!("factory-result-{index}-{name}-toggle")))
                    .role(gpui::Role::Button)
                    .aria_label(format!("{label}: {}", result_label(&name)))
                    .aria_expanded(open)
                    .self_start()
                    .text_xs()
                    .text_color(hx.tx2)
                    .cursor_pointer()
                    .hover(move |d| d.text_color(accent))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        if let Some(pane) = ws.run_pane_mut(&key)
                            && !pane.result_open.remove(&field)
                        {
                            pane.result_open.insert(field.clone());
                        }
                        cx.notify();
                    }))
                    .child(label)
            });
            div()
                .flex()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .flex_none()
                        .w(px(RESULT_LABEL_W))
                        .overflow_hidden()
                        .text_xs()
                        .line_height(px(RESULT_LINE_H))
                        .text_color(hx.tx2)
                        .child(result_label(&name)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(body)
                        .children(toggle),
                )
        });
        div().flex().flex_col().gap_1p5().children(rows).into_any_element()
    }

    /// A click on attempt `index`'s header in run pane `key`: open it when
    /// it is collapsed, collapse it when it is open, for as long as this run
    /// and stage stay chosen.
    fn toggle_factory_attempt(&mut self, key: &RunPaneKey, index: usize, cx: &mut Context<Self>) {
        let page = self.factory_view.as_mut().map(|v| &mut v.pane);
        let Some(pane) = pane_mut(page, &mut self.task_run_panes, key) else {
            return;
        };
        let newest = pane
            .chosen
            .as_deref()
            .and_then(|id| board_entry(&self.factory_board, id))
            .zip(pane.open_stage.as_deref())
            .and_then(|(e, stage)| e.run.attempts.iter().rposition(|a| a.stage == stage));
        let Some(newest) = newest else {
            return;
        };
        let open = attempt_open(index, newest, pane.attempts_toggled.get(&index).copied());
        pane.attempts_toggled.insert(index, !open);
        cx.notify();
    }

    /// The controls of the stage run `e` stopped at, for its `action` (not
    /// `None`; the caller checks the record is that stage's), pinned under
    /// the record: feedback and Approve for an approval, the question and
    /// the answer box for a question, the reason and its actions for a hold,
    /// Retry for a stall or a failure. The feedback box grows to
    /// [`NOTE_MAX_LINES`] lines and the answer box to [`ANSWER_LINES`], the
    /// question and the reason to [`footer_text_max_h`] of a window
    /// `viewport_h` tall, then they scroll, so the record keeps its room.
    #[allow(clippy::too_many_arguments)]
    fn render_factory_controls(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        action: RowAction,
        viewport_h: f32,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let run_id = e.run.id.clone();
        // A box not made yet (a pane made without a window) is left out
        // until the next sync makes it.
        // The editor sets the box's height ([`NOTE_MAX_LINES`]): the New
        // Task dialog's floor would hold it taller than its text. Enter does
        // what the box's send button does (`answer`: Send answer, else Send
        // feedback); Shift+Enter starts a new line.
        let box_for = |label: &'static str, editor: &Option<Entity<Editor>>, answer: bool, cx: &mut Context<Self>| {
            editor.as_ref().map(|editor| {
                let input = super::new_task::task_input(label, editor, true, None, hx, cx).min_h(px(0.0));
                let (key, run_id) = (key.clone(), run_id.clone());
                reply_keys(input, editor, cx, move |ws, window, cx| {
                    let enabled = ws.run_pane(&key).is_some_and(|pane| {
                        if answer {
                            pane.answer_sendable(cx)
                        } else {
                            pane.feedback_sendable(cx)
                        }
                    });
                    if enabled {
                        ws.factory_send_from_view(&key, &run_id, answer, window, cx);
                    }
                })
            })
        };
        // The hint at the left of the buttons under a reply box.
        let hint = || {
            div()
                .flex_1()
                .whitespace_nowrap()
                .text_xs()
                .text_color(hx.tx2)
                .child(REPLY_HINT)
        };
        // The hint (while its box is drawn) and the buttons: on a narrow
        // pane the buttons wrap under it, still on the right.
        let hint_row = |buttons: gpui::Div, boxed: bool| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(boxed, |d| d.child(hint()))
                .child(buttons.ml_auto())
        };
        // Free text (a question, a hold's reason): up to a few lines, then
        // it scrolls in place.
        let text_max_h = footer_text_max_h(viewport_h);
        let text_box = |id: &'static str, text: String| {
            let id = gpui::SharedString::from(id);
            contain_scroll(div().id(id.clone()), &pane.scroll(&id))
                .max_h(px(text_max_h))
                .overflow_y_scroll()
                .text_sm()
                .line_height(px(FOOTER_TEXT_LINE_H))
                .text_color(hx.tx0)
                .child(text)
        };
        // A narrow pane wraps the buttons rather than clipping them.
        let buttons = div().flex().flex_wrap().justify_end().gap_2();
        let controls = match (&e.run.state, action) {
            (RunState::AwaitingApproval { .. }, RowAction::Approve | RowAction::Review) => {
                let note = pane.feedback_sendable(cx);
                // An idea's plan: split it or build it as one. Read from the
                // run itself, so a plan never shows a plain Approve.
                let bp = self.factory_entry_blueprint(e);
                let awaits_plan = awaits_plan_review(bp, &e.run);
                let plan_items = bp.and_then(|bp| e.run.awaiting_plan_items(bp)).map(|i| i.len());
                let approve_label = match plan_items {
                    Some(1) => "Build as one PR".to_string(),
                    Some(n) => format!("Split into {n} PRs"),
                    None => "Approve".to_string(),
                };
                let approve_id = match plan_items {
                    Some(1) => "factory-record-build-as-one",
                    _ => "factory-record-approve",
                };
                // Send answers: shown in place of Approve while an answer is
                // not the recommendation (`can_send`: it is enabled).
                let send_answers = pane.send_answers_button(&run_id, cx);
                let feedback_box = box_for("Feedback", &pane.feedback, false, cx);
                let boxed = feedback_box.is_some();
                let send_id = run_id.clone();
                let send_key = key.clone();
                let send_feedback = fv_button("factory-send-feedback", "Send feedback", false, note, hx)
                    .when(note, |d| {
                        d.on_click(cx.listener(move |ws, _, window, cx| {
                            ws.factory_send_from_view(&send_key, &send_id, false, window, cx)
                        }))
                    });
                // A plan of several items (or whose items do not read) is
                // also offered as one PR, a secondary choice before the split.
                let split = awaits_plan && plan_items != Some(1);
                let as_one = |enabled: bool, cx: &mut Context<Self>| {
                    let key = key.clone();
                    let run_id = run_id.clone();
                    let why = if enabled { "Build the whole plan in one pull request" } else { CHANGED_ANSWER_TIP };
                    fv_button("factory-record-build-as-one", "Build as one PR", false, enabled, hx)
                        .tooltip(tip(why))
                        .when(enabled, |d| {
                            d.on_click(cx.listener(move |ws, _, window, cx| {
                                ws.factory_approve_as_one_from_view(&key, &run_id, window, cx)
                            }))
                        })
                };
                let key = key.clone();
                let row = match send_answers {
                    None => buttons
                        .child(send_feedback)
                        .when(split, |d| d.child(as_one(true, cx)))
                        .child(fv_button(approve_id, approve_label, true, true, hx).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.factory_approve_review_from_view(&key, &run_id, window, cx)
                            }),
                        )),
                    Some(can_send) => buttons
                        .child(send_feedback)
                        .when(split, |d| d.child(as_one(false, cx)))
                        .child(
                            fv_button(approve_id, approve_label, false, false, hx)
                                .tooltip(tip(CHANGED_ANSWER_TIP)),
                        )
                        .child(
                            fv_button("factory-send-answers", "Send answers", true, can_send, hx)
                                .when(can_send, |d| {
                                    d.on_click(cx.listener(move |ws, _, window, cx| {
                                        ws.factory_send_answers_from_view(&key, &run_id, window, cx)
                                    }))
                                }),
                        ),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(feedback_box)
                    .child(hint_row(row, boxed))
            }
            (RunState::NeedsYou { question, .. }, RowAction::Answer) => {
                let can_send = pane.answer_sendable(cx);
                let answer_box = box_for("Answer", &pane.answer, true, cx);
                let boxed = answer_box.is_some();
                let key = key.clone();
                let send = fv_button("factory-send-answer", "Send answer", true, can_send, hx).when(can_send, |d| {
                    d.on_click(cx.listener(move |ws, _, window, cx| {
                        ws.factory_send_from_view(&key, &run_id, true, window, cx)
                    }))
                });
                // Who asks, with Expand (a long question reads better in
                // the reader) and Copy.
                let stage = run_stage(&e.run);
                let title = reader_title(&stage, None, "Question");
                let source = question.clone();
                let expand = quiet_button("factory-footer-question-expand", "Expand", true, false, hx)
                    .tooltip(tip("Read this in a larger view"))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.open_factory_reader(title.clone(), source.clone(), &source, window, cx)
                    }));
                let asks = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().size(px(8.0)).rounded_full().bg(hx.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.accent)
                            .child(format!("The {stage} stage is asking you")),
                    )
                    .child(expand)
                    .child(copy_button("factory-footer-question-copy", question.clone(), hx, cx));
                // The frame around the box, so its padding is not taken
                // from the text's height.
                let question_box = div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(tint(hx.accent, 0.4))
                    .bg(tint(hx.accent, 0.06))
                    .child(text_box("factory-footer-question", question.clone()));
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(asks)
                    .child(question_box)
                    .children(answer_box)
                    .child(hint_row(buttons.child(send), boxed))
            }
            (_, RowAction::Held) => div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(e.run.held.clone().map(|reason| text_box("factory-footer-held", reason)))
                .child(buttons.child(self.render_held_actions(e, "factory-record", hx, cx))),
            (_, RowAction::Dismiss) => div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(e.run.held.clone().map(|reason| text_box("factory-footer-held", reason)))
                .child(
                    buttons.child(self.render_dismiss_held_button(
                        gpui::SharedString::from(format!("factory-record-dismiss-{run_id}")),
                        run_id.clone(),
                        hx,
                        cx,
                    )),
                ),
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
    /// each button does, every output with its value as formatted text (an
    /// Expand to the reader, a Copy button for its raw text, and an Open
    /// button for a file), and when the run moves on.
    fn render_factory_review(
        &self,
        pane: &RunPane,
        key: &RunPaneKey,
        e: &BoardEntry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let review = pane.review.as_ref().filter(|r| r.run_id() == e.run.id)?;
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
            let markdown = review.values.get(i).cloned().flatten();
            // A value in formatted text reads in the reader, too.
            let expand = markdown
                .as_ref()
                .filter(|m| item.coverage.is_none() && reader_opens(m.read(cx).source()))
                .map(|m| {
                    let title = reader_title(&run_stage(&e.run), None, &item.name);
                    let key = key.clone();
                    // Read on the click, not on every frame.
                    let raw = move |ws: &Self, _: &App| {
                        let review = ws.run_pane(&key)?.review.as_ref()?;
                        review.brief.items.get(i)?.value.clone()
                    };
                    expand_button(format!("factory-review-expand-{i}"), title, m.clone(), raw, hx, cx)
                });
            let copy = item.value.clone().map(|raw| {
                copy_button(format!("factory-review-copy-{i}"), raw, hx, cx)
            });
            let value = match (&item.coverage, markdown) {
                (Some(rows), _) => coverage_table(i, rows, &pane.scroll(&coverage_id(i)), hx).into_any_element(),
                (None, Some(markdown)) => {
                    let id = gpui::SharedString::from(format!(
                        "factory-review-value-{i}-{}",
                        markdown.entity_id().as_u64()
                    ));
                    let scroll = pane.scroll(&id);
                    value_box(id, &markdown, REVIEW_MAX_LINES, &scroll, hx, cx).into_any_element()
                }
                (None, None) => div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child("not given")
                    .into_any_element(),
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
                        .children(expand)
                        .children(copy)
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
                .children(match &brief.plan {
                    Some(PlanChoice::Split(summary)) => Some(split_summary_box(summary, hx)),
                    _ => None,
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(hx.tx1)
                        .child(brief.actions.clone()),
                )
                .children(items)
                .children(brief.moves_on_when.as_ref().map(|when| {
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(format!("Moves on when: {when}"))
                }))
                .into_any_element(),
        )
    }

    /// The open questions, under a heading with their count: each one
    /// numbered, in the record's larger text, its options as a column of
    /// choices that wrap (the picked one marked, the recommended one
    /// tagged), why that one is recommended, and a box for an answer of
    /// one's own, whose text, when there is some, is the answer instead.
    fn render_factory_questions(
        &self,
        answers: &ReviewAnswers,
        key: &RunPaneKey,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = answers.questions().len();
        let heading = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .child(if count == 1 { "A question for you" } else { "Questions for you" }),
                    )
                    .when(count > 1, |d| {
                        d.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(tint(hx.accent, 0.16))
                                .text_xs()
                                .text_color(hx.accent)
                                .child(count.to_string()),
                        )
                    }),
            )
            .child(div().text_xs().text_color(hx.tx1).child(QUESTIONS_HINT));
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
            let rows = options.into_iter().enumerate().map(|(j, option)| {
                let picked = other.is_none() && answers.chosen[i].as_deref() == Some(option.as_str());
                let recommended = q.recommended.as_deref() == Some(option.as_str());
                self.render_question_option(i, j, option, picked, recommended, key, hx, cx)
            })
            .collect::<Vec<_>>();
            let why = q.why.as_ref().filter(|w| !w.trim().is_empty()).map(|why| {
                div()
                    .text_xs()
                    .text_color(hx.tx1)
                    .child(format!("Why the recommendation: {why}"))
            });
            // Enter sends the answers, as Send answers does, only while that
            // button shows and is enabled.
            let other_box = answers.other[i].as_ref().map(|editor| {
                let input = super::new_task::task_input("Your own answer", editor, false, None, hx, cx);
                let (key, run_id) = (key.clone(), answers.run_id().to_string());
                let typed = editor.clone();
                input.on_action(cx.listener(move |ws, _: &::menu::Confirm, window, cx| {
                    if composing(&typed, window, cx) {
                        return;
                    }
                    let enabled = ws
                        .run_pane(&key)
                        .and_then(|pane| pane.send_answers_button(&run_id, cx))
                        .unwrap_or(false);
                    if enabled {
                        ws.factory_send_answers_from_view(&key, &run_id, window, cx);
                    }
                }))
            });
            let number = div()
                .flex_none()
                .mt(px(1.0))
                .size(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(tint(hx.accent, 0.16))
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.accent)
                .child((i + 1).to_string());
            div()
                .id(gpui::SharedString::from(format!("factory-question-{i}")))
                .flex()
                .gap_2p5()
                .pt_3()
                .when(i > 0, |d| d.border_t_1().border_color(hx.border))
                .child(number)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .line_height(px(20.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(q.question.clone()),
                        )
                        .child(
                            div()
                                .id(gpui::SharedString::from(format!("factory-question-{i}-options")))
                                .role(gpui::Role::RadioGroup)
                                .aria_label(q.question.clone())
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(rows),
                        )
                        .children(why)
                        .children(other_box),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading)
            .children(cards)
            .into_any_element()
    }

    /// Option `option` (`j`) of open question `i`, as a choice the width of
    /// its card whose text wraps: a dot (filled while `picked`), the text,
    /// and a Recommended tag on the `recommended` one.
    #[allow(clippy::too_many_arguments)]
    fn render_question_option(
        &self,
        i: usize,
        j: usize,
        option: String,
        picked: bool,
        recommended: bool,
        key: &RunPaneKey,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let dot = div()
            .flex_none()
            .mt(px(3.0))
            .size(px(14.0))
            .rounded_full()
            .border_1()
            .border_color(if picked { hx.accent } else { hx.border2 })
            .flex()
            .items_center()
            .justify_center()
            .when(picked, |d| d.child(div().size(px(6.0)).rounded_full().bg(hx.accent)));
        let tag = recommended.then(|| {
            div()
                .flex_none()
                .px_1p5()
                .rounded_md()
                .border_1()
                .border_color(tint(hx.accent, 0.5))
                .text_xs()
                .text_color(hx.accent)
                .child("Recommended")
        });
        let hover = hx.surface_hover;
        let label = if recommended { format!("{option} (recommended)") } else { option.clone() };
        div()
            .id(gpui::SharedString::from(format!("factory-question-{i}-option-{j}")))
            .role(gpui::Role::RadioButton)
            .aria_label(label)
            .aria_selected(picked)
            .flex()
            .items_start()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(if picked { tint(hx.accent, 0.6) } else { hx.border })
            .bg(if picked { tint(hx.accent, 0.1) } else { hx.bg0 })
            .cursor_pointer()
            .hover(move |d| d.bg(hover))
            .child(dot)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .line_height(px(20.0))
                    .text_color(if picked { hx.tx0 } else { hx.tx1 })
                    .child(option.clone()),
            )
            .children(tag)
            .on_click(cx.listener({
                let key = key.clone();
                move |ws, _, window, cx| ws.pick_factory_answer(&key, i, &option, window, cx)
            }))
    }

    /// Pick `option` as the answer to open question `index` of run pane
    /// `key`'s chosen run, emptying its "Other…" box.
    fn pick_factory_answer(
        &mut self,
        key: &RunPaneKey,
        index: usize,
        option: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(answers) = self.run_pane_mut(key).and_then(|p| p.answers.as_mut()) else {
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

    /// The record's **Approve** in run pane `key`: with open questions,
    /// approve with their answers (refused unless every one is the
    /// recommendation); without, approve as the list does.
    fn factory_approve_review_from_view(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answers = self
            .run_pane(key)
            .and_then(|p| p.answers.as_ref())
            .filter(|a| a.run_id() == run_id);
        let Some(answers) = answers else {
            self.factory_approve_from_view(key, run_id, window, cx);
            return;
        };
        if !answers.matched(cx) {
            return;
        }
        let answers = answers.review_answers(cx);
        if self.factory_approve_with(run_id, answers, window, cx) {
            self.factory_review_taken(key, run_id, cx);
        }
    }

    /// **Send answers**: run pane `key`'s chosen run's answers to its open
    /// questions, with the feedback box's text as a note, rerun the stage.
    /// With no answer given, the note alone is sent as feedback; with
    /// neither, nothing happens.
    fn factory_send_answers_from_view(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let note = pane.feedback_text(cx).trim().to_string();
        let answers = pane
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
            self.factory_review_taken(key, run_id, cx);
        }
        cx.notify();
    }

    /// The record's **Build as one PR** in run pane `key`: the idea's plan
    /// is built in one pull request, not split. Refused, as Approve is,
    /// while an answer to an open question is not the recommendation.
    fn factory_approve_as_one_from_view(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answers = self
            .run_pane(key)
            .and_then(|p| p.answers.as_ref())
            .filter(|a| a.run_id() == run_id);
        if answers.is_some_and(|a| !a.matched(cx)) {
            return;
        }
        if self.factory_approve_as_one(run_id, window, cx) {
            self.factory_review_taken(key, run_id, cx);
        }
    }

    /// Run `run_id`'s review was acted on from run pane `key`: its feedback
    /// draft and answers are moot.
    fn factory_review_taken(&mut self, key: &RunPaneKey, run_id: &str, cx: &mut App) {
        self.factory_draft_taken(run_id);
        let Some(pane) = self.run_pane_mut(key) else {
            return;
        };
        if pane.chosen.as_deref() != Some(run_id) {
            return;
        }
        pane.set_feedback("", cx);
        if pane.answers.as_ref().is_some_and(|a| a.run_id() == run_id) {
            pane.answers = None;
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

    /// A click on tab `part` of attempt `index` of run pane `key`'s chosen
    /// run: select it, or close its panel when it is the selected one
    /// ([`next_tab`]). The prompt is read from its kept copy now, once.
    pub(crate) fn toggle_factory_expand(
        &mut self,
        key: &RunPaneKey,
        index: usize,
        part: Expand,
        cx: &mut Context<Self>,
    ) {
        let tasks_root = self.data_dir.join("tasks");
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let current = pane.expanded.get(&index).map(|(p, _)| *p);
        let tab = match next_tab(current, part) {
            None => None,
            Some(part) => {
                let Some(text) = pane
                    .chosen
                    .as_deref()
                    .and_then(|id| board_entry(&self.factory_board, id))
                    .and_then(|e| part_text(&tasks_root, self.factory_entry_blueprint(e), e, index, part))
                else {
                    return;
                };
                Some((part, new_markdown(&text, cx)))
            }
        };
        let Some(pane) = self.run_pane_mut(key) else {
            return;
        };
        match tab {
            Some(tab) => {
                pane.expanded.insert(index, tab);
            }
            None => {
                pane.expanded.remove(&index);
            }
        }
        // A tab picked or closed by hand is never overridden by a default.
        pane.tabs_defaulted = true;
        cx.notify();
    }

    /// Set the tabs of run pane `key`'s chosen run's open stage's attempts to their
    /// defaults ([`default_tab`]): the newest one's result, else its kept
    /// prompt; none for the others. Choosing another run or stage closes
    /// every tab; the default is then given once, as soon as the newest
    /// attempt has something to show (it may not have started, or kept its
    /// prompt, yet), unless a tab was picked or closed by hand first.
    pub(super) fn sync_factory_tabs(&mut self, key: &RunPaneKey, cx: &mut App) {
        let tasks_root = self.data_dir.join("tasks");
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        let Some(shown) = pane.chosen.clone().zip(pane.open_stage.clone()) else {
            return;
        };
        let fresh = pane.tabs_for.as_ref() != Some(&shown);
        if !fresh && pane.tabs_defaulted {
            return;
        }
        let entry = board_entry(&self.factory_board, &shown.0);
        let tab = entry.and_then(|e| {
            let i = e.run.attempts.iter().rposition(|a| a.stage == shown.1)?;
            let a = &e.run.attempts[i];
            let part = default_tab(true, a.result.is_some(), e.kept_prompts.contains(&i))?;
            Some((i, part))
        });
        if let Some(pane) = self.run_pane_mut(key)
            && fresh
        {
            pane.expanded.clear();
            pane.attempts_toggled.clear();
            pane.result_open.clear();
            pane.tabs_for = Some(shown.clone());
            pane.tabs_defaulted = false;
        }
        let Some((index, part)) = tab else {
            return;
        };
        let Some(text) = board_entry(&self.factory_board, &shown.0)
            .and_then(|e| part_text(&tasks_root, self.factory_entry_blueprint(e), e, index, part))
        else {
            return;
        };
        let markdown = new_markdown(&text, cx);
        let Some(pane) = self.run_pane_mut(key) else {
            return;
        };
        pane.expanded.insert(index, (part, markdown));
        pane.tabs_defaulted = true;
    }

    /// Send run pane `key`'s feedback box's text (`answer` false) or its
    /// answer box's on run `run_id`, emptying the box once it is taken.
    /// Nothing happens when it is blank.
    fn factory_send_from_view(
        &mut self,
        key: &RunPaneKey,
        run_id: &str,
        answer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.run_pane(key) else {
            return;
        };
        // With open questions, feedback carries the answers too.
        if !answer && pane.answers.as_ref().is_some_and(|a| a.run_id() == run_id) {
            if !pane.feedback_text(cx).trim().is_empty() {
                self.factory_send_answers_from_view(key, run_id, window, cx);
            }
            return;
        }
        let (editor, text) = if answer {
            (pane.answer.clone(), pane.answer_text(cx))
        } else {
            (pane.feedback.clone(), pane.feedback_text(cx))
        };
        let text = text.trim().to_string();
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
            match editor {
                Some(editor) => editor.update(cx, |e, cx| e.set_text("", window, cx)),
                None => {
                    if let Some(pane) = self.run_pane_mut(key) {
                        if answer {
                            pane.set_answer("", cx);
                        } else {
                            pane.set_feedback("", cx);
                        }
                    }
                }
            }
            self.factory_draft_taken(run_id);
        }
        cx.notify();
    }

    /// The record's **Open terminal** and the run header's **Open task**: leave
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_takes_most_of_a_tall_window_when_the_record_has_room() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(near(panel_max_h(Some(900.0), 1000.0), 600.0));
        assert!(near(panel_max_h(Some(1400.0), 1500.0), 900.0));
    }

    #[test]
    fn a_panel_stays_shorter_than_the_record_it_scrolls_in() {
        // The record under the header and graph is shorter than 60 % of
        // the window: the panel leaves room above or below it to scroll
        // the record with the pointer.
        assert_eq!(panel_max_h(Some(500.0), 1000.0), 500.0 - RECORD_MARGIN);
        // A task's Factory tab in a split: less still.
        assert_eq!(panel_max_h(Some(400.0), 1000.0), 400.0 - RECORD_MARGIN);
    }

    #[test]
    fn before_the_record_is_measured_the_window_decides() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(near(panel_max_h(None, 1000.0), 600.0));
        assert!(near(panel_max_h(Some(0.0), 1000.0), 600.0), "an unlaid record has no height");
    }

    #[test]
    fn a_panel_never_shrinks_below_its_old_ten_lines() {
        let ten_lines = 10.0 * EDITOR_LINE_H + 2.0 * PANEL_PAD + 2.0;
        assert_eq!(panel_max_h(None, 300.0), ten_lines);
        assert_eq!(panel_max_h(None, 0.0), ten_lines);
        assert_eq!(panel_max_h(Some(200.0), 1000.0), ten_lines);
    }

    #[test]
    fn a_box_keeps_the_wheel_only_while_it_can_move_its_way() {
        // Up is a positive delta; offsets run from 0 (top) to -400 (bottom).
        // At the top: up passes on, down scrolls the box.
        assert!(!keeps_wheel(0.0, 20.0, 400.0), "at the top, up goes to the page");
        assert!(keeps_wheel(0.0, -20.0, 400.0));
        // In the middle: the box takes both ways.
        assert!(keeps_wheel(-200.0, 20.0, 400.0));
        assert!(keeps_wheel(-200.0, -20.0, 400.0));
        // At the bottom: down passes on, up scrolls the box.
        assert!(!keeps_wheel(-400.0, -20.0, 400.0), "at the bottom, down goes to the page");
        assert!(keeps_wheel(-400.0, 20.0, 400.0));
        // A few pixels short of an end still moves.
        assert!(keeps_wheel(-3.0, 20.0, 400.0));
        assert!(keeps_wheel(-397.0, -20.0, 400.0));
        // Under half a pixel of room is none.
        assert!(!keeps_wheel(-0.2, 20.0, 400.0));
        assert!(!keeps_wheel(-399.8, -20.0, 400.0));
    }

    #[test]
    fn a_box_that_fits_never_keeps_the_wheel() {
        assert!(!keeps_wheel(0.0, 20.0, 0.0));
        assert!(!keeps_wheel(0.0, -20.0, 0.0));
        assert!(!keeps_wheel(0.0, -20.0, -5.0));
    }

    #[test]
    fn a_wheel_that_moves_nothing_is_not_kept() {
        assert!(!keeps_wheel(-200.0, 0.0, 400.0));
    }

    #[test]
    fn an_offset_past_the_end_counts_as_the_end() {
        // Wheel events between two layouts leave the offset unclamped.
        assert!(!keeps_wheel(-450.0, -20.0, 400.0));
        assert!(keeps_wheel(-450.0, 20.0, 400.0));
        assert!(!keeps_wheel(30.0, 20.0, 400.0));
        assert!(keeps_wheel(30.0, -20.0, 400.0));
    }

    #[test]
    fn the_footers_question_grows_with_the_window_within_its_bounds() {
        let line = FOOTER_TEXT_LINE_H;
        // A tall window: the most lines, not a fifth of it.
        assert_eq!(footer_text_max_h(2000.0), FOOTER_TEXT_MAX_LINES as f32 * line);
        // A middling one: a fifth of it.
        assert_eq!(footer_text_max_h(800.0), 160.0);
        // A short one: never under the fewest lines.
        assert_eq!(footer_text_max_h(200.0), FOOTER_TEXT_MIN_LINES as f32 * line);
    }

    #[test]
    fn a_result_rows_name_reads_as_words() {
        assert_eq!(result_label("summary"), "Summary");
        assert_eq!(result_label("open_questions"), "Open questions");
        assert_eq!(result_label("pr_url"), "Pr url");
        assert_eq!(result_label(""), "");
    }

    #[test]
    fn a_value_is_cut_only_when_taller_than_its_lines() {
        let limit = RESULT_CUT_LINES * RESULT_LINE_H;
        // Not laid out yet: no Show all until the next frame measures it.
        assert!(!is_cut(None, limit));
        assert!(!is_cut(Some(RESULT_LINE_H), limit));
        // Exactly three lines, give or take rounding, is not cut.
        assert!(!is_cut(Some(limit), limit));
        assert!(!is_cut(Some(limit + 0.4), limit));
        assert!(is_cut(Some(4.0 * RESULT_LINE_H), limit));
    }

    #[test]
    fn the_reader_names_the_stage_attempt_and_part() {
        assert_eq!(reader_title("spec", Some(2), part_label(Expand::Result)), "spec · attempt 2 · Result");
        assert_eq!(reader_title("plan", Some(1), part_label(Expand::Prompt)), "plan · attempt 1 · Prompt");
        assert_eq!(reader_title("spec", Some(3), part_label(Expand::Inputs)), "spec · attempt 3 · Inputs");
    }

    #[test]
    fn a_review_value_in_the_reader_is_named_by_its_stage_and_output() {
        assert_eq!(reader_title("spec", None, "decisions"), "spec · decisions");
    }

    #[test]
    fn only_text_with_something_in_it_opens_in_the_reader() {
        assert!(!reader_opens(""));
        assert!(!reader_opens("  \n\t"));
        assert!(reader_opens("**decisions**\n\n- one"));
    }
}
