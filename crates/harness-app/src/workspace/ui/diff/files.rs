//! The changed-files list and the focused single-file view.

use super::*;
use crate::workspace::file_list::{self, ListEntry};

/// How far each level of the list is indented, in px.
const LIST_INDENT: f32 = 12.0;

/// The colour of a file's status letter.
pub(crate) fn change_color(hx: &HarnessTheme, change: Change) -> Rgba {
    match change {
        Change::Added => hx.green,
        Change::Deleted => hx.red,
        Change::Renamed => hx.accent,
        _ => hx.amber,
    }
}

/// A file's `+adds −dels`, or `bin` for a binary file, whose counts are
/// always zero.
pub(crate) fn diff_counts(hx: &HarnessTheme, file: &worktrees::DiffFile) -> Vec<AnyElement> {
    let cell = |color: Rgba, text: String| {
        div()
            .flex_none()
            .text_xs()
            .font_family(hx.font_ui)
            .text_color(color)
            .child(text)
            .into_any_element()
    };
    if file.binary {
        return vec![cell(hx.tx2, "bin".to_string())];
    }
    vec![
        cell(hx.green, format!("+{}", file.adds)),
        cell(hx.red, format!("−{}", file.dels)),
    ]
}

impl HarnessWorkspace {
    /// The changed files as the list arranges them: `repo` set in a task
    /// diff, where `key` is `repo/path` and `path` is relative to the repo.
    pub(crate) fn list_files(&self) -> Vec<file_list::ListFile<'_>> {
        // The flattened `diff.files` is built from `unified_diff.files` in the
        // same order, so the two line up one to one.
        if !self.unified_diff.files.is_empty()
            && self.unified_diff.files.len() == self.diff.files.len()
        {
            return self
                .unified_diff
                .files
                .iter()
                .zip(&self.diff.files)
                .map(|(uf, f)| file_list::ListFile {
                    repo: Some(uf.repo.as_str()),
                    key: f.path.as_str(),
                    path: uf.file.path.as_str(),
                    adds: f.adds,
                    dels: f.dels,
                })
                .collect();
        }
        self.diff
            .files
            .iter()
            .map(|f| file_list::ListFile {
                repo: None,
                key: f.path.as_str(),
                path: f.path.as_str(),
                adds: f.adds,
                dels: f.dels,
            })
            .collect()
    }

    /// Where a list heading's collapse state is kept: per worktree, so each
    /// task remembers its own.
    fn diff_group_key(&self, id: &str) -> String {
        let wt = self.resolve().map(|r| r.key).unwrap_or_default();
        format!("{wt}\n{id}")
    }

    /// The list's rows, with this worktree's collapsed headings applied.
    pub(crate) fn list_entries(&self, files: &[file_list::ListFile<'_>]) -> Vec<ListEntry> {
        let wt = self.resolve().map(|r| r.key).unwrap_or_default();
        file_list::file_list_entries(files, &|id| {
            self.diff_groups.get(&format!("{wt}\n{id}")).copied()
        })
    }

    /// Collapse or expand a list heading. The focused file stays focused even
    /// when it is now hidden: the body keeps showing it and its heading takes
    /// the open-row tint.
    pub(crate) fn set_diff_group_collapsed(
        &mut self,
        id: &str,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        // Pinned before the change, so collapsing the group of the file the
        // body falls back to does not swap the body to another file.
        if self.diff_focus.is_none() {
            self.diff_focus = self.focused_file();
        }
        let key = self.diff_group_key(id);
        self.diff_groups.insert(key, collapsed);
        cx.notify();
    }

    /// The changed-file list.
    ///
    /// In two-pane it is the left column and a click *selects*; in the narrow
    /// layout it is the whole surface and a click *expands* the file's diff
    /// beneath its own row, so the diff stays next to the name it belongs to.
    ///
    /// Files sit under one heading per directory (see `file_list`), with
    /// openOrchestra's `.harness/` files folded into a section at the bottom.
    /// In two-pane each entry is exactly one child of the list, so ↑/↓ can
    /// scroll to an entry by its index.
    pub(crate) fn render_file_list(
        &self,
        hx: &HarnessTheme,
        two_pane: bool,
        body_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let worktree_key = self.resolve().map(|r| r.key);
        let mut files = div()
            .id("diff-files")
            .flex()
            .flex_col()
            .min_h_0()
            .items_start()
            .overflow_scroll()
            .track_scroll(&self.diff_files_scroll)
            .px_2()
            .pb_1();
        files = if two_pane {
            files.flex_none().w(px(self.prefs.diff_list_width))
        } else {
            files.flex_1()
        };
        if self.diff.files.is_empty() {
            files = files.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child("no changes vs merge-base"),
            );
            return files.into_any_element();
        }

        let list = self.list_files();
        let entries = self.list_entries(&list);
        drop(list);
        let focused = if two_pane { self.focused_file() } else { None };
        let records: HashMap<&str, &worktrees::DiffFile> = self
            .diff
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        for (i, entry) in entries.iter().enumerate() {
            match entry {
                ListEntry::Repo(name) => {
                    // Unified task diff: group by project instead of
                    // prefixing every path with the repo name.
                    files = files.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .w_full()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(hx.tx2)
                                    .child(name.clone()),
                            ),
                    );
                }
                ListEntry::Section(g) | ListEntry::Dir(g) => {
                    let section = matches!(entry, ListEntry::Section(_));
                    let holds_focus = g.collapsed
                        && focused.as_deref().is_some_and(|f| g.keys.iter().any(|k| k == f));
                    files = files.child(self.render_list_heading(hx, i, g, section, holds_focus, cx));
                }
                ListEntry::File { key, name, indent } => {
                    let Some(file) = records.get(key.as_str()) else {
                        continue;
                    };
                    let open = focused.as_deref() == Some(key.as_str());
                    files = self.append_diff_file_row(
                        files,
                        hx,
                        i,
                        key,
                        name,
                        *indent,
                        file,
                        worktree_key.as_deref(),
                        two_pane,
                        open,
                        body_width,
                        cx,
                    );
                }
            }
        }

        files.into_any_element()
    }

    /// A directory heading, or the `.harness/` section's: the path dim and
    /// middle-ellipsized, and a click collapses or expands it. The section
    /// always shows its file count and totals, a directory only while
    /// collapsed.
    fn render_list_heading(
        &self,
        hx: &HarnessTheme,
        i: usize,
        g: &file_list::Group,
        section: bool,
        holds_focus: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = g.id.clone();
        let collapsed = g.collapsed;
        let count = g.keys.len();
        let summary = (section || collapsed).then(|| {
            format!(
                "{count} file{}",
                if count == 1 { "" } else { "s" }
            )
        });
        div()
            .id(("diffgroup", i))
            .flex()
            .flex_none()
            .w_full()
            .items_center()
            .gap_1()
            .pl(px(8.0 + LIST_INDENT * f32::from(g.indent)))
            .pr_2()
            .py_0p5()
            .mt_1()
            .rounded_md()
            .text_xs()
            .font_family(hx.font_ui)
            .text_color(hx.tx2)
            .cursor_pointer()
            // A collapsed heading holding the file the body shows takes the
            // open-row tint, so you can still see where it is.
            .when(holds_focus, |d| d.bg(tint(hx.accent, 0.2)))
            .when(!holds_focus, |d| d.hover(|d| d.bg(hx.surface)))
            .tooltip(tip(g.path.clone()))
            .on_click(cx.listener(move |ws, _, _, cx| {
                ws.set_diff_group_collapsed(&id, !collapsed, cx);
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(8.0))
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_shrink(1.0)
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .when(section, |d| d.text_color(hx.tx1))
                    .child(g.label.clone()),
            )
            .children(summary.map(|s| div().flex_none().pl_1().child(s)))
            .when(section || collapsed, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(hx.green)
                        .child(format!("+{}", g.adds)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(hx.red)
                        .child(format!("−{}", g.dels)),
                )
            })
    }

    /// Append one changed-file row (and, in accordion mode, its body) to the
    /// file list. `key` is the stable identity; `name` is what the row shows
    /// (the file name, its directory being the heading above it). `open` is
    /// whether the two-pane body shows this file.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_diff_file_row(
        &self,
        mut files: gpui::Stateful<gpui::Div>,
        hx: &HarnessTheme,
        i: usize,
        key: &str,
        name: &str,
        indent: u8,
        file: &worktrees::DiffFile,
        worktree_key: Option<&str>,
        two_pane: bool,
        focused: bool,
        body_width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let expanded = self.expanded.contains(key);
        let open = if two_pane { focused } else { expanded };
        let reviewed = worktree_key.is_some_and(|k| self.review.is_reviewed(k, key));
        let badge_color = change_color(hx, file.change);
        let check_path = key.to_string();
        let toggle_path = key.to_string();
        let edit_path = key.to_string();
        let md_path = key.to_string();
        let body_key = key.to_string();
        let group = gpui::SharedString::from(format!("difffile-{i}"));

        files = files.child(
            div()
                .id(("difffile", i))
                .group(group.clone())
                .flex()
                .w_full()
                .items_center()
                .gap_2()
                .pl(px(8.0 + LIST_INDENT * f32::from(indent)))
                .pr_2()
                .py_1()
                .rounded_md()
                // The open file in the accent tint: the plain surface colour
                // it used to get was too close to the list's own background
                // to tell which file the diff beside it belonged to.
                .when(two_pane && open, |d| d.bg(tint(hx.accent, 0.2)))
                .when(!two_pane && open, |d| d.bg(hx.surface))
                .cursor_pointer()
                .when(!(two_pane && open), |d| d.hover(|d| d.bg(hx.surface)))
                .tooltip(tip(key.to_string()))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    if two_pane {
                        ws.diff_focus = Some(toggle_path.clone());
                        // So ↑/↓ move through the list from here.
                        window.focus(&ws.diff_surface_focus, cx);
                    } else if !ws.expanded.remove(&toggle_path) {
                        ws.expanded.insert(toggle_path.clone());
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .id(("reviewed", i))
                        .flex_none()
                        .w(px(14.0))
                        .text_xs()
                        .font_family(hx.font_ui)
                        .text_color(if reviewed { hx.green } else { hx.tx2 })
                        .cursor_pointer()
                        .tooltip(tip(if reviewed {
                            "Mark not reviewed"
                        } else {
                            "Mark reviewed"
                        }))
                        .hover(|d| d.text_color(hx.green))
                        .child(if reviewed { "☑" } else { "☐" })
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.toggle_reviewed(&check_path, true, cx);
                        })),
                )
                .when(!two_pane, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(8.0))
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(if expanded { "▾" } else { "▸" }),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        // text_sm = Zed's default label size, so file names
                        // match the Files and Git panels beside this tab.
                        .text_sm()
                        .font_family(hx.font_ui)
                        .text_color(if two_pane && open {
                            hx.tx0
                        } else if reviewed {
                            hx.tx2
                        } else {
                            hx.tx1
                        })
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis_middle()
                        .child(name.to_string()),
                )
                // The status letter sits right of the name, so names line
                // up at one indent whatever their status.
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(hx.font_ui)
                        .text_color(badge_color)
                        .child(file.change.badge().to_string()),
                )
                .when(
                    !two_pane && open && crate::markdown_preview::is_markdown(name),
                    |d| {
                        let previewing =
                            self.md_preview.as_ref().is_some_and(|(f, _)| f == &md_path);
                        let p = md_path.clone();
                        d.child(
                            div()
                                .id(("md-toggle", i))
                                .flex_none()
                                .px_1()
                                .rounded_md()
                                .text_xs()
                                .text_color(if previewing { hx.accent } else { hx.tx2 })
                                .cursor_pointer()
                                .tooltip(tip("Toggle Markdown preview"))
                                .hover(|h| h.bg(hx.surface_hover))
                                .child(if previewing { "◨" } else { "◧" })
                                .on_click(cx.listener(move |ws, _, _, cx| {
                                    cx.stop_propagation();
                                    ws.toggle_md_preview(&p, cx);
                                })),
                        )
                    },
                )
                .children(diff_counts(hx, file))
                // Open in editor: separate from the row click so expanding or
                // focusing the inline diff stays a pure review gesture. Shown
                // only on the hovered or open row (the file header has it too);
                // faded rather than removed so the row keeps its width.
                .child(
                    div()
                        .id(("edit-file", i))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .text_color(hx.tx2)
                        .cursor_pointer()
                        .tooltip(tip("Open in editor"))
                        .hover(|d| d.text_color(hx.accent))
                        .when(!open, |d| {
                            d.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
                        })
                        .child(
                            ::ui::Icon::new(::ui::IconName::File).size(::ui::IconSize::Indicator),
                        )
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            cx.stop_propagation();
                            ws.open_diff_file(&edit_path, window, cx);
                        })),
                ),
        );

        if expanded && !two_pane {
            match self.md_preview.as_ref().filter(|(f, _)| f == &body_key) {
                Some((_, md)) => {
                    files = files.child(
                        div()
                            .w_full()
                            .h(px(360.0))
                            .my_1()
                            .rounded_md()
                            .bg(hx.bg0)
                            .border_1()
                            .border_color(hx.border)
                            .child(md.clone()),
                    );
                }
                None => {
                    files = files.child(self.render_diff_body(hx, &body_key, true, body_width, cx))
                }
            }
        }
        files
    }

    /// Mark a file reviewed or not, and save. `collapse` folds its accordion
    /// body away once it is reviewed, which the list checkbox does; focus
    /// never moves.
    pub(crate) fn toggle_reviewed(&mut self, key: &str, collapse: bool, cx: &mut Context<Self>) {
        let Some(r) = self.resolve() else { return };
        let now = !self.review.is_reviewed(&r.key, key);
        self.review.set_reviewed(&r.key, key, now);
        self.review.save(&self.review_path);
        if now && collapse {
            self.expanded.remove(key);
        }
        cx.notify();
    }

    /// ↑/↓ in the two-pane layout: show the previous or next *visible* file,
    /// in list order, and scroll the list to keep it in view. Files under a
    /// collapsed heading are skipped. Stops at the ends rather than wrapping.
    /// Returns whether the key was used.
    pub(crate) fn step_diff_file(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        if self.diff.files.is_empty() {
            return false;
        }
        let current = self.focused_file();
        let (next, row) = {
            let list = self.list_files();
            let entries = self.list_entries(&list);
            let order = file_list::file_order(&list);
            let visible = file_list::visible_files(&entries);
            let next = file_list::step_file(&order, &visible, current.as_deref(), down);
            let row = next.as_deref().and_then(|n| {
                entries
                    .iter()
                    .position(|e| matches!(e, ListEntry::File { key, .. } if key == n))
            });
            (next, row)
        };
        if let Some(next) = next {
            self.diff_focus = Some(next);
            if let Some(row) = row {
                self.diff_files_scroll.scroll_to_item(row);
            }
            cx.notify();
        }
        true
    }

    /// Which file the two-pane layout is showing.
    ///
    /// Falls back to the first file the list shows so the right column is
    /// never blank while there is something to review (an empty pane beside a
    /// populated list reads as a failure to load rather than as "nothing
    /// selected"), and never to a file inside the collapsed `.harness/`
    /// section.
    pub(crate) fn focused_file(&self) -> Option<String> {
        self.diff_focus
            .clone()
            .filter(|f| self.diff.files.iter().any(|file| &file.path == f))
            .or_else(|| {
                let list = self.list_files();
                let entries = self.list_entries(&list);
                file_list::default_file(&file_list::file_order(&list), &entries)
            })
    }

    /// The right-hand column: the focused file's diff, or its Markdown preview.
    pub(crate) fn render_focused_diff(
        &self,
        hx: &HarnessTheme,
        body_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file) = self.focused_file() else {
            return div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(hx.tx2)
                .child("no changes vs merge-base")
                .into_any_element();
        };
        // The two branches need opposite containers, which is why this is not
        // one `div` with a `match` inside it.
        //
        // The markdown preview is a plain child that grows to its content, so it
        // needs an ancestor that scrolls. The diff body is a `uniform_list`,
        // which needs the exact reverse: gpui's own docs say it renders only the
        // visible subset "when rendered into a container with overflow-y: hidden
        // and a fixed (or max) height". Give it a scrolling ancestor instead and
        // its height resolves against its content rather than the pane — and a
        // virtualized list's content is one measured item, so the whole diff
        // collapses to a ~30px strip with the pane empty beneath it. It looks
        // like the diff failed to load; it is actually the list doing exactly
        // what an auto height asks of it.
        let container = div()
            .id("diff-focused")
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .p_1();
        let body = match self.md_preview.as_ref().filter(|(f, _)| f == &file) {
            Some((_, md)) => container
                .overflow_scroll()
                .child(div().size_full().child(md.clone()))
                .into_any_element(),
            // Horizontal only: long lines still scroll sideways, while the
            // vertical axis stays hidden so the list keeps its definite height.
            None => container
                .overflow_x_scroll()
                .child(self.render_diff_body(hx, &file, false, body_width, cx))
                .into_any_element(),
        };
        // The file's header bar sits above the body and outside it, so it
        // does not scroll away with the rows.
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .children(self.render_diff_file_header(hx, &file, cx))
            .child(body)
            .into_any_element()
    }
}
