//! The bar above the two-pane body naming the file it shows, with the
//! actions for that file. It sits outside the virtualized rows, so it stays
//! put while the diff scrolls.

use super::files::{change_color, diff_counts};
use super::*;

impl HarnessWorkspace {
    /// `☐ Viewed  M  src/dir/name.rs  +3 −1  ◧  ▯` for the file `key`.
    ///
    /// Viewed does what the list's checkbox does (marks the file reviewed and
    /// saves) without moving to another file. A rename reads
    /// `old/path → new/path`.
    pub(crate) fn render_diff_file_header(
        &self,
        hx: &HarnessTheme,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let file = self.diff.files.iter().find(|f| f.path == key)?;
        // The path git knows, relative to its repo: in a task diff the key
        // carries the repo name, which the list's heading already shows.
        let (path, renamed_from) = match self.file_diff_source(key) {
            Some((_, _, record)) => (record.path, record.renamed_from),
            None => (file.path.clone(), file.renamed_from.clone()),
        };
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), path.clone()),
        };
        let reviewed = self
            .resolve()
            .is_some_and(|r| self.review.is_reviewed(&r.key, key));
        let check_key = key.to_string();
        let edit_key = key.to_string();
        let md_key = key.to_string();
        let previewing = self.md_preview.as_ref().is_some_and(|(f, _)| f == key);

        let bar = div()
            .id("diff-file-header")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_w_0()
            .h(px(28.0))
            .px_2()
            .border_b_1()
            .border_color(hx.border)
            .text_xs()
            .font_family(hx.font_ui)
            .child(
                div()
                    .id("diff-file-viewed")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(if reviewed { hx.green } else { hx.tx1 })
                    .hover(|d| d.bg(hx.surface).text_color(hx.green))
                    .tooltip(tip(if reviewed {
                        "Mark not reviewed"
                    } else {
                        "Mark reviewed"
                    }))
                    .child(if reviewed { "☑" } else { "☐" })
                    .child("Viewed")
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        ws.toggle_reviewed(&check_key, false, cx);
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(change_color(hx, file.change))
                    .child(file.change.badge().to_string()),
            )
            .child(
                div()
                    .id("diff-file-path")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .tooltip(tip(match &renamed_from {
                        Some(old) => format!("{old} → {path}"),
                        None => path.clone(),
                    }))
                    .children(renamed_from.as_ref().map(|old| {
                        div()
                            .flex_shrink(1.0)
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(hx.tx2)
                            .child(format!("{old} → "))
                    }))
                    .child(
                        div()
                            .flex_shrink(1.0)
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(hx.tx2)
                            .child(dir),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(hx.tx0)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name.clone()),
                    ),
            )
            .children(diff_counts(hx, file))
            .when(crate::markdown_preview::is_markdown(&name), |d| {
                d.child(
                    div()
                        .id("diff-file-md")
                        .flex_none()
                        .px_1()
                        .rounded_md()
                        .text_color(if previewing { hx.accent } else { hx.tx2 })
                        .cursor_pointer()
                        .tooltip(tip("Toggle Markdown preview"))
                        .hover(|h| h.bg(hx.surface_hover))
                        .child(if previewing { "◨" } else { "◧" })
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            ws.toggle_md_preview(&md_key, cx);
                        })),
                )
            })
            .child(
                div()
                    .id("diff-file-edit")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(16.0))
                    .text_color(hx.tx2)
                    .cursor_pointer()
                    .tooltip(tip("Open in editor"))
                    .hover(|d| d.text_color(hx.accent))
                    .child(::ui::Icon::new(::ui::IconName::File).size(::ui::IconSize::Indicator))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.open_diff_file(&edit_key, window, cx);
                    })),
            );
        Some(bar.into_any_element())
    }
}
