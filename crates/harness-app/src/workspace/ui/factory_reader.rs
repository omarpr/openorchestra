//! The Factory reader: **Expand** on a stage attempt's panel (its prompt,
//! inputs or result) or on a review value shows that formatted text over
//! the window at full height, with its own scroll, a **Copy** and × (or
//! Esc) to close. It shows the text as it was when opened.

use super::super::*;
use super::factory_record::{copy_button, new_markdown, quiet_button, record_markdown};

/// The reader's widest, so its lines stay easy to follow.
const READER_W: f32 = 900.0;

/// The open reader.
pub(crate) struct FactoryReader {
    /// `<stage> · attempt N · <part>`, or `<stage> · <output>` for a review
    /// value ([`super::factory_record::reader_title`]).
    title: String,
    /// What its **Copy** copies: what the panel's own Copy does.
    raw: String,
    /// Its own copy of the formatted text, so the panel and the reader are
    /// never one element drawn twice.
    markdown: Entity<markdown::Markdown>,
    /// Where the keyboard goes while it is open, for Esc.
    focus: FocusHandle,
}

/// A quiet **Expand** `id` that opens the reader titled `title` on
/// `markdown`'s formatted text, its Copy copying what `raw` gives (the
/// formatted text's own when `None`). Both are read on the click.
pub(super) fn expand_button(
    id: impl Into<gpui::SharedString>,
    title: String,
    markdown: Entity<markdown::Markdown>,
    raw: impl Fn(&HarnessWorkspace, &App) -> Option<String> + 'static,
    hx: &HarnessTheme,
    cx: &mut Context<HarnessWorkspace>,
) -> gpui::Stateful<gpui::Div> {
    quiet_button(id, "Expand", true, false, hx)
        .tooltip(tip("Read this in a larger view"))
        .on_click(cx.listener(move |ws, _, window, cx| {
            let source = markdown.read(cx).source().to_string();
            let raw = raw(ws, cx).unwrap_or_else(|| source.clone());
            ws.open_factory_reader(title.clone(), raw, &source, window, cx)
        }))
}

impl HarnessWorkspace {
    /// Open the reader on formatted text `source`, titled `title`, its Copy
    /// copying `raw`, with the keyboard in it.
    pub(super) fn open_factory_reader(
        &mut self,
        title: String,
        raw: String,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.factory_reader = Some(FactoryReader {
            title,
            raw,
            markdown: new_markdown(source, cx),
            focus,
        });
        cx.notify();
    }

    /// Close the reader; the keyboard goes back to what it covered.
    fn close_factory_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_reader.take().is_some() {
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    /// While the reader is open, the keyboard stays in it. `false` when it
    /// is closed.
    pub(crate) fn focus_factory_reader(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(reader) = &self.factory_reader else {
            return false;
        };
        if !reader.focus.contains_focused(window, cx) {
            window.focus(&reader.focus, cx);
        }
        true
    }

    /// The reader, when it is open.
    pub(crate) fn render_factory_reader(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let reader = self.factory_reader.as_ref()?;
        let close = quiet_button("factory-reader-close", "×", true, false, hx)
            .aria_label("Close")
            .text_sm()
            .tooltip(tip("Close (Esc)"))
            .on_click(cx.listener(|ws, _, window, cx| ws.close_factory_reader(window, cx)));
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(reader.title.clone()),
            )
            .child(copy_button("factory-reader-copy", reader.raw.clone(), hx, cx))
            .child(close);
        let body = div()
            .id("factory-reader-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(hx.border)
            .bg(hx.bg0)
            .text_xs()
            .child(record_markdown(&reader.markdown, hx, cx));
        let card = div()
            .key_context("HarnessModal")
            .track_focus(&reader.focus)
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| ws.close_factory_reader(window, cx)))
            .w(px(READER_W))
            .max_w(gpui::relative(0.92))
            .h(gpui::relative(0.88))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            // A press in the card is not one outside it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .child(header)
            .child(body);
        // The backdrop occludes the record under it: no hover, tooltips or
        // scroll reach it.
        Some(self.dialog_backdrop(
            "factory-reader-backdrop",
            card,
            |ws, window, cx| ws.close_factory_reader(window, cx),
            cx,
        ))
    }
}
