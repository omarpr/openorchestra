//! Syntax colours for the diff body, from the same language registry and
//! theme the editor pane uses.
//!
//! Whole files are highlighted, not hunk fragments: a line inside a string
//! or comment that opened above the hunk is only coloured right when the
//! parser saw where it opened. The new side is the worktree file, the old side
//! the base's copy, and each row takes its colours from its own side by line
//! number. Rows draw plain first; colours arrive when the highlight is done.

use super::*;

/// Above either limit, on either side, a file is not highlighted at all.
const MAX_HIGHLIGHT_LINES: usize = 20_000;
const MAX_HIGHLIGHT_BYTES: usize = 1_000_000;

/// One line's syntax runs: byte ranges of the line and their highlight.
pub(crate) type LineRuns = Runs<language::HighlightId>;

/// One side of a file: each line's text (to check a row against) and runs.
pub(crate) struct SideSyntax {
    lines: Vec<(String, LineRuns)>,
}

/// Both sides of a highlighted file, as far as they exist.
pub(crate) struct FileSyntax {
    old: Option<SideSyntax>,
    new: Option<SideSyntax>,
}

impl FileSyntax {
    /// The runs for `row`: removed rows from the old side, the rest from the
    /// new side, by line number. `None` when the line read then is not the
    /// row's text (the file changed since, or the row is not a file line),
    /// so stale ranges never land on the wrong text.
    fn runs_for(&self, row: &DiffRow) -> Option<&LineRuns> {
        let side = match row.kind {
            DiffLineKind::Removed => self.old.as_ref()?,
            DiffLineKind::Added | DiffLineKind::Context => self.new.as_ref()?,
            _ => return None,
        };
        let (text, runs) = side.lines.get(row.number?.checked_sub(1)? as usize)?;
        (text == &row.text).then_some(runs)
    }
}

/// A file's highlight in its cache: running, done, or not highlighted
/// (unknown language, binary, too large, unreadable).
pub(crate) enum SyntaxState {
    Pending,
    Ready(Arc<FileSyntax>),
    Plain,
}

/// What the row renderers need to colour a row.
pub(crate) struct RowSyntax {
    pub file: Arc<FileSyntax>,
    pub theme: Arc<theme::SyntaxTheme>,
}

impl RowSyntax {
    /// Whether `row` has syntax colours (its line was highlighted).
    pub(crate) fn covers(&self, row: &DiffRow) -> bool {
        self.file.runs_for(row).is_some()
    }

    /// `row`'s syntax highlights as styles, at 0.75 opacity on context rows
    /// so they stay dimmer than the changed lines.
    pub(crate) fn styles(&self, row: &DiffRow) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        let Some(runs) = self.file.runs_for(row) else {
            return Vec::new();
        };
        let dim = row.kind == DiffLineKind::Context;
        runs.iter()
            .filter_map(|(range, id)| {
                let mut style = *self.theme.get(*id)?;
                if dim {
                    style.color = style.color.map(|c| c.opacity(0.75));
                }
                Some((range.clone(), style))
            })
            .collect()
    }
}

/// Runs of one line, tagged with `T` (a highlight).
type Runs<T> = Vec<(std::ops::Range<usize>, T)>;

/// Split whole-text runs into per-line runs, with each line's text (no
/// line ending). Runs crossing a line break are cut at it.
pub(crate) fn split_runs<T: Copy>(
    text: &str,
    runs: impl IntoIterator<Item = (std::ops::Range<usize>, T)>,
) -> Vec<(String, Runs<T>)> {
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut start = 0;
    for segment in text.split_inclusive('\n') {
        let content = segment.strip_suffix('\n').unwrap_or(segment);
        let content = content.strip_suffix('\r').unwrap_or(content);
        lines.push((start, content));
        start += segment.len();
    }
    let mut out: Vec<(String, Runs<T>)> = lines
        .iter()
        .map(|(_, content)| (content.to_string(), Vec::new()))
        .collect();
    let mut runs: Runs<T> = runs.into_iter().collect();
    runs.sort_by_key(|(range, _)| range.start);
    let mut first = 0;
    for (range, id) in runs {
        while first + 1 < lines.len() && lines[first + 1].0 <= range.start {
            first += 1;
        }
        let mut line = first;
        while line < lines.len() && lines[line].0 < range.end {
            let (line_start, content) = lines[line];
            let s = range.start.max(line_start) - line_start;
            let e = (range.end - line_start).min(content.len());
            if s < e {
                out[line].1.push((s..e, id));
            }
            line += 1;
        }
    }
    out
}

/// Both sides of `record`, highlighted with `language`. `None` when the file
/// is over the size limits on either side.
fn highlight_file(
    language: &Arc<language::Language>,
    worktree: &Path,
    base: &str,
    record: &worktrees::DiffFile,
) -> Option<FileSyntax> {
    let new_text = if record.change == Change::Deleted {
        None
    } else {
        let abs = worktree.join(&record.path);
        // A side over the limit leaves the whole file plain, not just that
        // side: checked before reading, so a huge file is never loaded.
        if std::fs::metadata(&abs).is_ok_and(|m| m.len() as usize > MAX_HIGHLIGHT_BYTES) {
            return None;
        }
        std::fs::read_to_string(&abs).ok()
    };
    let old_text = (!record.untracked && record.change != Change::Added)
        .then(|| {
            let old_path = record.renamed_from.as_deref().unwrap_or(&record.path);
            let bytes = GitWorktrees::new(SystemRunner).file_bytes_at(worktree, base, old_path)?;
            String::from_utf8(bytes).ok()
        })
        .flatten();
    for text in [&new_text, &old_text].into_iter().flatten() {
        if text.len() > MAX_HIGHLIGHT_BYTES || text.lines().count() > MAX_HIGHLIGHT_LINES {
            return None;
        }
    }
    if new_text.is_none() && old_text.is_none() {
        return None;
    }
    let side = |text: Option<String>| {
        text.map(|text| SideSyntax {
            lines: split_runs(&text, language.highlight_text(text.as_str(), 0..text.len())),
        })
    };
    let syntax = FileSyntax {
        old: side(old_text),
        new: side(new_text),
    };
    // A language the registry knows but has no highlights for (no grammar
    // or no queries) colours nothing: keep today's plain rows for it.
    let coloured = [&syntax.old, &syntax.new]
        .into_iter()
        .flatten()
        .any(|side| side.lines.iter().any(|(_, runs)| !runs.is_empty()));
    coloured.then_some(syntax)
}

impl HarnessWorkspace {
    /// `file`'s syntax colours, highlighted off the UI thread and cached
    /// with its rows. `None` while that runs, and for a file that is not
    /// highlighted.
    pub(crate) fn file_syntax(&self, file: &str, cx: &mut Context<Self>) -> Option<Arc<FileSyntax>> {
        match self.syntax_cache.borrow().get(file) {
            Some(SyntaxState::Ready(syntax)) => return Some(syntax.clone()),
            Some(SyntaxState::Pending | SyntaxState::Plain) => return None,
            None => {}
        }
        let (worktree, base, record) = self.file_diff_source(file)?;
        if record.binary {
            self.syntax_cache
                .borrow_mut()
                .insert(file.to_string(), SyntaxState::Plain);
            return None;
        }
        self.syntax_cache
            .borrow_mut()
            .insert(file.to_string(), SyntaxState::Pending);
        let registry = crate::workspace_host::app_state(cx).languages.clone();
        let generation = self.diff_gen;
        let key = file.to_string();
        cx.spawn(async move |view, cx| {
            let path = PathBuf::from(&record.path);
            let syntax = match registry.load_language_for_file_path(&path).await {
                Ok(language) => {
                    cx.background_spawn(async move {
                        highlight_file(&language, &worktree, &base, &record)
                    })
                    .await
                }
                Err(_) => None,
            };
            let _ = view.update(cx, |ws, cx| {
                if ws.diff_gen != generation {
                    return;
                }
                let state = match syntax {
                    Some(syntax) => SyntaxState::Ready(Arc::new(syntax)),
                    None => SyntaxState::Plain,
                };
                ws.syntax_cache.borrow_mut().insert(key, state);
                cx.notify();
            });
        })
        .detach();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::split_runs;
    use std::sync::Arc;

    #[test]
    fn a_rust_file_is_coloured_from_the_theme_across_a_multi_line_string() {
        let keyword = gpui::hsla(0.6, 0.8, 0.6, 1.0);
        let string = gpui::hsla(0.3, 0.8, 0.6, 1.0);
        let style = |color| gpui::HighlightStyle {
            color: Some(color),
            ..Default::default()
        };
        let theme = theme::SyntaxTheme::new([
            ("keyword".to_string(), style(keyword)),
            ("string".to_string(), style(string)),
        ]);
        let lang = Arc::new(
            crate::curated_languages::build("rust", tree_sitter_rust::LANGUAGE).unwrap(),
        );
        lang.set_theme(&theme);
        let text = "fn main() {\n    let s = \"one\ntwo\";\n}\n";
        let lines = split_runs(text, lang.highlight_text(text, 0..text.len()));
        let colour_at = |line: usize, col: usize| {
            lines[line]
                .1
                .iter()
                .find(|(r, _)| r.contains(&col))
                .and_then(|(_, id)| theme.get(*id))
                .and_then(|s| s.color)
        };
        assert_eq!(colour_at(0, 0), Some(keyword), "`fn`");
        assert_eq!(colour_at(1, 4), Some(keyword), "`let`");
        // Line 3 alone does not look like a string; the whole file does.
        assert_eq!(lines[2].0, "two\";");
        assert_eq!(colour_at(2, 0), Some(string));
    }

    #[test]
    fn runs_are_split_per_line_and_cut_at_line_breaks() {
        let text = "let a = 1;\n/* one\ntwo */ b\r\n\nend";
        // `let`, the number, a comment spanning two lines, and `end`.
        let runs = vec![(0..3, 'k'), (8..9, 'n'), (11..24, 'c'), (29..32, 'k')];
        let lines = split_runs(text, runs);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0].0, "let a = 1;");
        assert_eq!(lines[0].1, vec![(0..3, 'k'), (8..9, 'n')]);
        assert_eq!(lines[1], ("/* one".to_string(), vec![(0..6, 'c')]));
        // The CRLF line's text has no `\r`, and the run stops at the comment.
        assert_eq!(lines[2], ("two */ b".to_string(), vec![(0..6, 'c')]));
        assert_eq!(lines[3], (String::new(), vec![]));
        assert_eq!(lines[4], ("end".to_string(), vec![(0..3, 'k')]));
    }

    #[test]
    fn unsorted_runs_still_land_on_their_lines() {
        let lines = split_runs("ab\ncd\n", vec![(3..4, 2), (0..1, 1)]);
        assert_eq!(lines[0].1, vec![(0..1, 1)]);
        assert_eq!(lines[1].1, vec![(0..1, 2)]);
    }
}
