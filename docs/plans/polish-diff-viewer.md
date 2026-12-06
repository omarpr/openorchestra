# Plan: polish the diff viewer (OO-10)

Spec: [`docs/specs/polish-diff-viewer.md`](../specs/polish-diff-viewer.md)
(approved: everything in the spec, with the file list as flat folder groups,
`.harness/` collapsed into one section at the bottom and a gap marker that
reveals the whole gap).

The spec ships the work as two pull requests. PR 1 touches about 15 files across
three crates (`worktrees`, `training` and `harness-app`), which is too much
to review in one sitting, so this plan cuts it
into four items (1 to 4). Spec PR 2 is unchanged and becomes item 5. Each
item builds on the ones before it and leaves the app working if no later
item is ever built.

## Rules for every item

- Add a `CHANGELOG.md` Unreleased line for the item's user-visible change.
- App text has no em-dashes and no Oxford commas.
- Build, clippy and tests pass from `crates/harness-app`. The root workspace
  build skips that crate, so a green root build proves nothing. Also run
  `crates/worktrees` (and `crates/training` when `DiffFile` changes). Do not
  run `cargo fmt` on harness-app: the crate is not fmt-clean.
- `crates/worktrees` is checked on Windows in CI: keep it portable.
- Do the visual check in an isolated scratch app (its own .app, `HOME` and a
  short `TMUX_TMPDIR`, `TMUX` unset), never the user's running Dev app. Take
  screenshots of what the item changes.
- The spec's "Unchanged" list stays unchanged: Unified/Split and its width
  veto, base picker, push control, review bar, gutter comments, drag
  selection, double-click to edit, word emphasis, Markdown preview, the
  50,000-line cap, and what counts as a changed file and in the totals.

## Items

### 1. Folder-grouped file list with a collapsed `.harness/` section (spec PR 1)

**Goal.** The changed-files list groups files by directory under dim
headings, with file names under them. Everything under `.harness/` folds into
one section at the bottom of its repo, collapsed by default. Binary files are
marked `bin` instead of `+0 −0`. The body opens on the first visible file, and
↑/↓ walk visible rows only.

**Work.**

- `crates/worktrees/src/git.rs`: `DiffFile` gains `pub binary: bool`, set in
  `merge_diff` when numstat's adds and dels are both `-`, and in
  `untracked_summary` from the existing NUL-byte check. Fix every other
  construction site: `crates/harness-app/src/workspace/state/review.rs`
  (copy the field) and `crates/training/tests/harvest.rs`, plus tests.
- `crates/harness-app/src/workspace/diff_rows.rs` (or a new sibling module
  if that file is the wrong home): the pure list model `ListEntry` and
  `file_list_entries(files, collapsed)` from the spec. It handles root files
  first, directory groups sorted by path, files sorted by name, the
  `.harness/` section last with directories relative to `.harness/`, repo
  headings for a multi-repo task, and collapsed groups hiding their files.
  Group ids are `<repo>/<dir>` and `<repo>/.harness/`. The section defaults
  to collapsed and directories to expanded.
- Collapse state: a `HashMap<String, bool>` override map on
  `HarnessWorkspace` (`workspace.rs`, initialised in `construct.rs`), keyed
  by worktree key plus group id. It is not saved to disk, so it survives a
  refresh and a task switch and resets on restart.
- `workspace/ui/diff/files.rs`: `render_file_list` walks
  `file_list_entries`. Directory headings are dim, end in `/`, are
  middle-ellipsized, have the full path as tooltip and ▾/▸ to collapse. A
  collapsed heading shows its file count and `+adds −dels`. A collapsed
  heading that holds the focused file takes the open-row tint. A file row
  shows the checkbox, then the name (indented), then the status letter, then
  the counts (or `bin` in `tx2`), with the full path as tooltip. The row
  keeps its Markdown toggle as today (item 2 moves it in two-pane). The
  open-in-editor icon shows only on hover or for the open row (gpui `group`
  and `group_hover`). The accordion layout gets the same grouping, order,
  collapse and `bin` marker.
- `step_diff_file` and `focused_file` use `file_list_entries`. ↑/↓ step
  through visible file entries and call `scroll_to_item(entry index)`, which
  removes today's heading arithmetic. From a file in a collapsed group, ↑/↓
  go to the nearest visible row before or after the group. The fallback is
  the first visible file in list order, or the first file in list order if
  all are hidden. The focused file stays focused when its group collapses.

**Done when.**

- On a task like the spec's sandbox one: `index.html` sits at the top with no
  heading, then a `.claude/` group with `settings.local.json`, then a collapsed
  `▸ .harness/  16 files  +… −0` section at the bottom. Expanded, every
  `prompt.md` and `result.json` sits under a heading naming its run and stage.
- The body opens on `index.html`, not on a `.harness/` file.
- Headings collapse and expand. Collapsed ones show count and totals. The
  state survives a diff refresh and a task switch and back, and resets on
  restart.
- ↑/↓ skip collapsed groups and keep the row in view. Collapsing the focused
  file's group keeps the body on it and tints its heading.
- A multi-repo task has repo headings with directory groups and a `.harness/`
  section inside each repo. ↑/↓ cross repos in order.
- PNG rows show `bin`. Long directory paths middle-ellipsize with the full
  path in a tooltip, and file rows show their full path on hover.
- The narrow accordion layout shows the same grouping, `bin` marker and
  collapse. The Markdown toggle still works on the open row.
- Unit tests: `file_list_entries` (root files first, sorted groups,
  `.harness/` last and collapsed by default, relative directories inside it,
  multi-repo, collapsed groups hide files); `merge_diff` and
  `untracked_summary` set `binary`; ↑/↓ order over visible files and the
  first-visible fallback.
- Changelog line, build, clippy, tests and scratch-app screenshots of the
  two-pane list (`.harness/` collapsed and expanded) and the accordion.

**Files.** `crates/worktrees/src/git.rs`,
`crates/training/tests/harvest.rs`,
`crates/harness-app/src/workspace/state/review.rs`,
`crates/harness-app/src/workspace/diff_rows.rs`,
`crates/harness-app/src/workspace/ui/diff/files.rs`,
`crates/harness-app/src/workspace.rs`,
`crates/harness-app/src/workspace/construct.rs`, `CHANGELOG.md`.

### 2. Slimmer panel header and a file header bar (spec PR 1)

**Goal.** The `REVIEW <branch>` / `DIFF <branch>` row goes away, and Overview
joins the controls row. The focused file gets a header bar at the top of the
body that does not scroll away, and the body stops repeating the file name.

**Work.**

- `workspace/ui/diff/header.rs`: `render_diff_header` drops its first row in
  the dock and in the Diff tab. `review_overview_button` moves into the right
  group, before the Unified/Split toggle, keeping its tooltip and action. The
  base button tooltip reads `Comparing <branch> with <base label>. Click to
  change`. `Changed files` always reads `d/total reviewed` once the list has
  loaded, keeping the `(+N untracked not shown)` suffix. The narrow wrapping
  rules stay: the two groups wrap below ~400px and only the push control
  shrinks.
- New `workspace/ui/diff/file_header.rs` with `render_diff_file_header`,
  drawn by `render_focused_diff` above the body and outside the virtualized
  list. It shows the reviewed checkbox labelled `Viewed`, the status letter,
  the directory (dim) and the **file name**, `+adds −dels` (or `bin`), the
  Markdown preview toggle for Markdown files, and the open-in-editor icon. A
  rename reads `old/path → new/path`. Checking Viewed marks the file
  reviewed and saves, like the list checkbox, without moving focus.
- `workspace/ui/diff/body.rs`: skip the `FileHeader` row when building items
  for a single-file body, both in two-pane and in an accordion body. Skip it
  in the rendered items only and keep it in the parsed rows, because
  `target_line_for_row` stops at `FileHeader`. The `renamed from` /
  `renamed to` rows stay.
- The two-pane list row's Markdown toggle moves to the header bar. The
  accordion list row keeps it, since that layout has no header bar.

**Done when.**

- The branch row is gone in the dock and in a Diff tab. Overview sits in the
  controls row and opens the overview. The base tooltip reads
  `Comparing <branch> with <base>. Click to change`.
- `Changed files` reads `0/N reviewed` before any file is checked.
- The header bar shows Viewed, status, path, counts (or `bin`), the Markdown
  toggle (Markdown files only) and open-in-editor. Viewed and the list
  checkbox stay in sync and persist across a restart.
- No duplicate file-name row inside a two-pane or accordion body. Comments
  and click-to-edit still target the right lines.
- The dock header wraps cleanly below ~400px.
- Changelog line, build, clippy, tests and scratch-app screenshots of the
  dock (wide and narrow) and a Diff tab.

**Files.** `crates/harness-app/src/workspace/ui/diff/header.rs`,
`crates/harness-app/src/workspace/ui/diff/file_header.rs` (new),
`crates/harness-app/src/workspace/ui/diff/files.rs`,
`crates/harness-app/src/workspace/ui/diff/body.rs`,
`crates/harness-app/src/workspace/ui/diff.rs`, `CHANGELOG.md`.

### 3. `⋯ N lines hidden` gap markers that reveal the gap (spec PR 1)

**Goal.** Every place lines are hidden between or before hunks shows
`⋯ N lines hidden` (with git's section heading when there is one). A click
reveals the whole gap as context rows read from the worktree file.

**Work.**

- `workspace/diff_rows.rs`: `DiffRow` gains `gap: Option<(u32, u32)>` (first
  hidden new-side line, count), set on `HunkBreak` rows only. The break's
  `number` stays `None`. `readable_diff_lines` computes the count from the
  hunk header: `new_start − 1` for a file's first hunk, and
  `new_start − (new line after the previous hunk)` for later ones. It emits a
  `HunkBreak` before the first hunk whenever the count is above 0. New and
  deleted files have no gaps, and nothing comes after the last hunk.
- New pure `fill_gap(rows, gap_ix, new_text) -> Option<Vec<DiffRow>>` that
  replaces the break with numbered `Context` rows, or returns `None` when the
  file is too short.
- `workspace/ui/diff/body.rs`: draw a `HunkBreak` with a gap as the marker
  row at `diff_row_h()`, on `surface`, with hover and the tooltip
  `Show the hidden lines`, in unified and split view. A break with no gap
  keeps today's rule plus heading.
- State: `expanded_gaps: HashMap<String, BTreeSet<u32>>` on
  `HarnessWorkspace`. A click inserts the gap, reads the worktree file off
  the UI thread, applies `fill_gap` for every expanded gap of that file and
  replaces its `FileRows::Ready` entry, checking `diff_gen`. It also clears
  `diff_selection` for that file. `parsed_rows` applies the expansions after
  every fetch and drops gaps that no longer exist. A gap holding a line with
  a saved review comment counts as expanded without being in the set. If the
  file cannot be read, the click does nothing and the marker stays. There is
  no expand-all, and the state is not saved.

**Done when.**

- Gap markers read `⋯ N lines hidden` (`⋯ 1 line hidden` for one) with N
  matching the hunk headers in `git diff`, plus the section heading when git
  gives one. The lines before the first hunk get a marker, and nothing
  appears after the last hunk.
- A click reveals exactly the hidden lines with correct numbers, in unified
  and split view. Comments, selection, drag-select and double-click-to-edit
  work on them. The expansion survives a diff refresh and drops when the
  gap disappears.
- A gap holding a commented line starts expanded after a restart.
- Every body item, the marker included, is drawn at `diff_row_h()`.
- Unit tests: `readable_diff_lines` gap counts (first hunk, middle hunks,
  adjacent hunks, new file, deleted file); `fill_gap` (numbers, text, short
  file returns `None`).
- Changelog line, build, clippy, tests and scratch-app screenshots of a gap
  before and after a click, in unified and split view.

**Files.** `crates/harness-app/src/workspace/diff_rows.rs`,
`crates/harness-app/src/workspace/ui/diff/body.rs`,
`crates/harness-app/src/workspace.rs`,
`crates/harness-app/src/workspace/construct.rs`,
`crates/harness-app/src/diff_review.rs`, `CHANGELOG.md`.

### 4. Binary and image bodies (spec PR 1)

**Goal.** Opening a binary image (`png`, `jpg`, `jpeg`, `gif`, `webp`,
`bmp`, `ico`, case-insensitive) shows the image with a size caption, with
Before and After for a modified one. Any other binary shows
`Binary file not shown · N KB`. SVG stays a text diff.

**Work.**

- `crates/worktrees`: new `GitWorktrees::file_bytes_at(worktree, rev, path)
  -> Option<Vec<u8>>` that runs `git show <rev>:<path>`, refuses a rev that
  fails `is_safe_ref`, and caps the result at 20 MB. `CommandOutput::stdout`
  is a lossy `String` (`runner.rs`), so add a bytes variant to
  `CommandRunner` (a default method or a new one, with `SystemRunner` and the
  test fakes updated) rather than going through UTF-8. Keep it portable for
  Windows CI.
- New `workspace/ui/diff/binary.rs` with `render_binary_body`. It fetches
  bytes off the UI thread: the new side with `std::fs::read(worktree.join(rel))`
  and the old side with `file_bytes_at(base, old path)`. Bytes are cached per
  file and cleared with `row_cache`. Images decode through gpui's
  `Image` / `img(Arc<Image>)` and are fitted to the body width and at most
  360px tall (never scaled up), on `bg0`, under a caption like
  `After · W × H · 214 KB`. Added shows After, deleted shows Before, and
  modified or renamed shows Before and After side by side, stacked under
  `SPLIT_MIN_W`. A non-image, or an image that fails to decode, shows
  `Binary file not shown · N KB` (the base version's size for a deleted
  file). The body shows `loading…` while bytes load.
- `render_focused_diff` and the accordion body dispatch `binary` files to it.
  Line comments, selection and edit-on-type do not apply to it. Reviewed and
  open-in-editor still work.

**Done when.**

- An added PNG shows `After · W × H · N KB` and the image. A modified one
  shows Before and After (stacked in a narrow body), and a deleted one shows
  Before.
- A non-image binary shows `Binary file not shown · N KB`, and a corrupt
  image falls back to that line. An SVG still shows a text diff.
- Works in two-pane and in the accordion.
- Unit tests for `file_bytes_at` (reads bytes, refuses an unsafe rev,
  respects the cap) and for the image-extension check.
- Changelog line, build, clippy and tests (harness-app and worktrees), and
  scratch-app screenshots of an added image, a modified image and a non-image
  binary.

**Files.** `crates/worktrees/src/git.rs`, `crates/worktrees/src/runner.rs`,
`crates/harness-app/src/workspace/ui/diff/binary.rs` (new),
`crates/harness-app/src/workspace/ui/diff/files.rs`,
`crates/harness-app/src/workspace/ui/diff/body.rs`,
`crates/harness-app/src/workspace.rs`, `CHANGELOG.md`.

### 5. Syntax highlighting in the diff body (spec PR 2)

**Goal.** Code in the body is coloured by language with the editor's token
colours, for the curated languages the editor highlights. Rows draw plain
first and recolour when highlighting is ready.

**Work.**

- Get the language registry from `crate::workspace_host::app_state(cx).languages`
  and the syntax theme from the active zed theme (`harness_zed_theme.rs`).
  Before writing code, confirm what text type `Language::highlight_text`'s
  `HighlightSource` takes at the pinned zed rev.
- Per file, off the UI thread after rows are ready: resolve the language with
  `load_language_for_file_path`. Read the whole new-side text from the
  worktree file and the old side with `file_bytes_at` (item 4) as UTF-8.
  Highlight each side and split the runs into per-line ranges.
- Store per-row syntax ranges (new side for `Added` and `Context`, old side
  for `Removed`) in a cache keyed like `row_cache`, cleared with it and
  checked against `diff_gen`. Rows revealed by an expanded gap (item 3) are
  coloured too: highlighting is reapplied after the rows change.
- `diff_line_text` merges syntax colours with the existing emphasis
  backgrounds into one `StyledText`. Added and removed tints stay. Context
  rows draw syntax colours at 0.75 opacity.
- Files over 20,000 lines on either side, or over 1 MB, are not highlighted.

**Done when.**

- Rust, TypeScript, JSON, CSS, Python and Markdown files show colours that
  match the editor, and an unknown extension shows today's plain colours.
- Added and removed tints and word emphasis still show. Context rows read
  dimmer than changed rows.
- Rows appear as fast as before and colours arrive after. A file over the
  limits is not highlighted and stays responsive.
- A removed line is coloured from the old file and an added line from the
  new file (check a line inside a multi-line string or comment that starts
  outside the hunk). Lines revealed from a gap are coloured.
- Changelog line, build, clippy, tests and scratch-app screenshots in
  unified and split view.

**Files.** `crates/harness-app/src/workspace/ui/diff/body.rs`,
`crates/harness-app/src/workspace/ui/diff/syntax.rs` (new, suggested),
`crates/harness-app/src/workspace.rs`,
`crates/harness-app/src/harness_zed_theme.rs`, `CHANGELOG.md`.

## Coverage

| Requirement (spec) | Items |
| --- | --- |
| Header: `REVIEW`/`DIFF <branch>` row removed in dock and Diff tab | 2 |
| Header: Overview moves into the controls row, before Unified/Split | 2 |
| Header: base tooltip `Comparing <branch> with <base>. Click to change` | 2 |
| Header: `Changed files` always shows `d/N reviewed` | 2 |
| Header: narrow wrapping rules kept | 2 |
| List: files grouped by directory, dim middle-ellipsized headings, names indented | 1 |
| List: order (root files, sorted groups, `.harness/` last, names sorted) also drives ↑/↓ | 1 |
| List: multi-repo repo headings with groups inside | 1 |
| List: `.harness/` section at the bottom, collapsed by default, relative groups | 1 |
| List: every directory heading collapses, showing count and totals | 1 |
| List: collapse state per worktree for the app session, survives refresh | 1 |
| List: row layout (checkbox, name, status, counts), edit icon on hover or open only | 1 |
| List: binary rows show `bin` | 1 |
| List: full-path tooltip on file rows | 1 |
| List: ↑/↓ step visible rows only and keep the row in view | 1 |
| List: focused file stays focused when collapsed, heading tinted | 1 |
| List: `focused_file` fallback picks the first visible file | 1 |
| List: narrow accordion gets the same grouping, collapse, marker and order | 1 |
| File header bar: Viewed, status, path, counts or `bin`, Markdown toggle, edit; rename shown | 2 |
| File header: body `FileHeader` row dropped in two-pane and accordion bodies | 2 |
| File header: Viewed marks reviewed and saves, no focus move | 2 |
| Gaps: `⋯ N lines hidden` with section heading, before the first hunk, none after the last | 3 |
| Gaps: marker at `diff_row_h()`, `surface`, hover, tooltip | 3 |
| Gaps: click reveals the whole gap in unified and split, no expand-all | 3 |
| Gaps: expansion survives refresh, dropped when the gap goes | 3 |
| Gaps: unreadable file leaves the marker; no gaps for untracked or deleted files | 3 |
| Gaps: comments, selection and editing work on revealed lines; selection cleared | 3 |
| Gaps: a gap holding a commented line starts expanded | 3 |
| Binary: `DiffFile.binary` from numstat and the NUL check | 1 |
| Binary: image preview with caption, Before/After, stacked under `SPLIT_MIN_W` | 4 |
| Binary: non-image line `Binary file not shown · N KB` | 4 |
| Binary: `loading…` while loading, decode failure falls back | 4 |
| Binary: no comments or selection on these bodies; reviewed and edit still work | 4 |
| Binary: SVG stays a text diff | 4 |
| Syntax: colours from the editor's curated languages, others plain | 5 |
| Syntax: tints and word emphasis kept, context rows at 0.75 opacity | 5 |
| Syntax: rows plain first, colours arrive later | 5 |
| Syntax: no highlighting over 20,000 lines or 1 MB | 5 |
| Unchanged: controls, comments, preview, cap and totals keep working | 1, 2, 3, 4, 5 |
| Decision: PR 1 then PR 2 (PR 1 cut into items 1 to 4) | 1, 2, 3, 4, 5 |
| Decision: flat directory groups, not a nested tree | 1 |
| Decision: `.harness/` collapsed into one section, still counted | 1 |
| Decision: collapse state not saved to disk | 1 |
| Decision: whole-gap reveal from the worktree file, no expand-all | 3 |
| Decision: commented gaps start expanded | 3 |
| Decision: no marker after the last hunk | 3 |
| Decision: branch row removed in the Diff tab too, branch in the base tooltip | 2 |
| Decision: Before and After for modified images | 4 |
| Decision: image extensions only, SVG stays text | 4 |
| Decision: list edit icon only on hover or for the open row | 1 |
| Decision: status letter moves right of the name | 1 |
| Decision: context rows dimmer under highlighting | 5 |
| Decision and validation: app text style (no em-dashes or Oxford commas) | 1, 2, 3, 4, 5 |
| Validation PR 1: branch row gone, Overview in controls, base tooltip | 2 |
| Validation PR 1: `0/N reviewed` before any check | 2 |
| Validation PR 1: sandbox task grouping and collapsed `.harness/` | 1 |
| Validation PR 1: body opens on `index.html` | 1 |
| Validation PR 1: headings collapse, state survives refresh and task switch, resets on restart | 1 |
| Validation PR 1: ↑/↓ skip collapsed groups; collapsed focused group keeps body and tint | 1 |
| Validation PR 1: multi-repo grouping and ↑/↓ across repos | 1 |
| Validation PR 1: accordion grouping, marker, collapse, no duplicate name row | 1, 2 |
| Validation PR 1: middle-ellipsized directories and path tooltips | 1 |
| Validation PR 1: file header bar contents, Viewed in sync and persisted | 2 |
| Validation PR 1: gap counts and markers correct | 3 |
| Validation PR 1: revealing gaps in unified and split, comments, refresh | 3 |
| Validation PR 1: every body item at `diff_row_h()` | 3 |
| Validation PR 1: `bin` rows, image previews, non-image line, corrupt image | 1, 4 |
| Validation PR 1: unit tests (gap counts, `fill_gap`, `file_list_entries`, `binary`, ↑/↓) | 1, 3 |
| Validation PR 1 and 2: changelog line and text style | 1, 2, 3, 4, 5 |
| Validation PR 1 and 2: build, clippy, tests from `crates/harness-app` and `crates/worktrees`, no `cargo fmt` | 1, 2, 3, 4, 5 |
| Validation PR 1 and 2: visual check in an isolated scratch app | 1, 2, 3, 4, 5 |
| Validation PR 2: editor colours for curated languages, unknown plain | 5 |
| Validation PR 2: tints and emphasis kept, context dimmer | 5 |
| Validation PR 2: rows fast, colours later, big files skipped | 5 |
| Validation PR 2: old-side and new-side colouring correct | 5 |
