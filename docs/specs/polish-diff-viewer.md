# Polish the diff viewer (OO-10)

## Problem

The requester (Linear OO-10): "Let's polish the diff viewer on the right
side, there are things we can do to improve it. Do mocks if possible to show
up how we might improve it."

The viewer is the **Review** tool panel (and the same surface in a Diff tab):
`render_diff_surface` in `crates/harness-app/src/workspace/ui/diff.rs`, with
`ui/diff/header.rs` (header rows), `ui/diff/files.rs` (changed-files list,
focused file) and `ui/diff/body.rs` (rows, unified and split), fed by
`workspace/diff_rows.rs` (parsing) and `worktrees::GitWorktrees::file_diff`.

The ticket names no specific problems, so this spec picks them from the
current screen (`docs/screenshots/embedded-diff.png`, a factory task on the
`sandbox` project with 19 changed files):

1. **Same-named files can't be told apart.** The list leads with the file
   name and cuts the directory: six rows read `prompt.md .harne...`,
   `result.json .harness...`, `SKILL.md .harne...`. Which run or stage each
   belongs to is never visible.
2. **openOrchestra's own files bury the real change.** 16 of the 19 rows are
   under `.harness/` (factory prompts, results, proof screenshots), which a
   project without `.harness/` in its `.gitignore` reports as untracked. The
   one file the agent actually changed, `index.html`, is 1 of 19.
3. **Binary files look empty.** The three PNGs read `+0 −0`, and opening one
   shows a single numbered line, `Binary files /dev/null and b/x.png differ`.
4. **Hunk gaps say nothing.** Between hunks there is a blank row with a rule
   (empty when git gives no section heading). Lines 1 to 6 before the first
   hunk are hidden with no marker at all. There is no way to see the hidden
   lines without leaving the panel.
5. **The file in the body has a weak header.** It is a plain `index.html`
   row: no directory, status, counts or actions. Reviewed and Markdown
   preview live only on the list row.
6. **No syntax highlighting.** Every line is one colour per row kind, unlike
   the editor beside it.
7. **A redundant header row.** `REVIEW feat/page-updated` repeats the branch
   the title bar already shows and the tools panel title already says
   Review. It costs a 34px row above the controls.

## Mocks

Visual mocks (current vs proposed, dark theme, real theme colours) are
published as an artifact; its link is in this stage's result, not here,
because it is private to the requester. The text mocks below are the
reference.

### Current (two-pane dock, from the screenshot)

```
Review                                                        ▷  »
REVIEW  feat/page-updated                                  Overview
vs main ▾  Changed files 19                  Unified Split  +698 −0
 sandbox                       │ index.html
 ☐ ▯ M index.html       +2 −0  │  7    body { font-family: ...
 ☐ ▯ A settings.local.j… +44 −0 │  8    h1 { font-size: 1.6rem; ...
 ☐ ▯ A prompt.md .harne… +74 −0 │  9    .tagline { color: #666; ...
 ☐ ▯ A result.json .har… +9 −0  │ 10 +  .updated { color: #666; ...
 ☐ ▯ A prompt.md .harn… +107 −0 │ 11    ul { padding-left: 1.2rem; }
 ☐ ▯ A result.json .har… +9 −0  │ 12    footer { margin-top: 3rem; ...
   … 11 more .harness rows …   │ 13  </style>
 ☐ ▯ A after-branch.png  +0 −0  │ ──────────────────────────────────
 ☐ ▯ A before-base.png …  +0 −0  │ 15  <body>
 ☐ ▯ A status-tab-64.js… +8 −0  │ 16    <h1>OO Factory Sandbox</h1>
```

### Proposed (two-pane dock)

```
Review                                                        ▷  »
vs main ▾  Changed files 0/19 reviewed  Overview Unified Split +698 −0
 sandbox                       │ ☐ Viewed  M index.html   +2 −0   ◧  ▯
   index.html          M +2 −0 │ ⋯ 6 lines hidden                     
 .claude/                      │  7    body { font-family: system-ui…
   settings.local.json A +44   │  8    h1 { font-size: 1.6rem; …
 ▸ .harness/  16 files  +652   │  9    .tagline { color: #666; …
                               │ 10 +  .updated { color: #666; …
                               │ 11    ul { padding-left: 1.2rem; }
                               │ 12    footer { margin-top: 3rem; …
                               │ 13  </style>
                               │ ⋯ 1 line hidden                      
                               │ 15  <body>
                               │ 16    <h1>OO Factory Sandbox</h1>
```

### Proposed, `.harness/` expanded

```
 ▾ .harness/  16 files  +652
   factory/run-1795/spec-1/
     prompt.md         A +74
     result.json       A +9
   factory/run-1795/triage-1/
     prompt.md         A +107
     result.json       A +9
   proof/
     after-branch.png  A bin
     before-base.png   A bin
   skills/review/
     SKILL.md          A +111
```

### Proposed, an image opened

```
│ ☐ Viewed  A .harness/proof/before-base.png   bin           ▯
│                                                          
│   After · 1280 × 800 · 214 KB                              
│   ┌──────────────────────────────┐                        
│   │                              │                        
│   │         (the image)          │                        
│   │                              │                        
│   └──────────────────────────────┘                        
```

A modified image shows **Before** and **After** side by side (stacked when
the body is under `SPLIT_MIN_W`). A deleted image shows **Before** only. A
non-image binary shows one line: `Binary file not shown · 34 KB`.

## Behavior

The work lands in two pull requests (see Decisions): **PR 1** is items 1 to
5 and 7, **PR 2** is syntax highlighting (item 6).

### Header (PR 1)

- The `REVIEW <branch>` / `DIFF <branch>` row is removed in both the dock and
  the Diff tab.
- **Overview** moves into the controls row, in the right group, before the
  Unified/Split toggle. It keeps its tooltip and action.
- The base button's tooltip becomes `Comparing <branch> with <base label>.
  Click to change` (for example `Comparing feat/page-updated with main.
  Click to change`), so the branch is still one hover away in a Diff tab.
- `Changed files` always shows the reviewed count once the list has loaded:
  `Changed files  0/19 reviewed` rather than switching format at the first
  check. The `(+N untracked not shown)` suffix is unchanged.
- The narrow-dock wrapping rules stay: the left group (base, count) and right
  group (push, Overview, toggle, totals) wrap onto two lines below ~400px.
  The push control is still the only part that shrinks.

### Changed-files list (PR 1)

- Files are **grouped by their directory**. A directory heading row shows the
  directory path, dim, ending in `/`, middle-ellipsized when it does not fit,
  with the full path as its tooltip. File rows under it show only the file
  name, indented one step. Files at the repository root come first with no
  heading.
- Order: root files, then directory groups sorted by path, then the
  openOrchestra section (below). Inside a group, files sorted by name. The
  same order drives the ↑/↓ keys.
- In a multi-repo task the repo heading stays as today, and directory groups
  sit inside each repo.
- **openOrchestra files**: every file under `.harness/` goes into one section
  at the bottom of its repo, headed `▸ .harness/  16 files  +652 −0`. It is
  **collapsed by default**. Inside it, directory groups are shown relative to
  `.harness/` (`factory/run-1795/spec-1/`). Clicking the heading expands or
  collapses it.
- Every directory heading can also be collapsed and expanded with a click
  (▾/▸). Collapsed headings show their file count and `+adds −dels`.
- Expanded/collapsed state is kept per worktree for the life of the app, not
  saved to disk. A `.harness/` section the user expanded stays expanded across
  diff refreshes.
- A file row shows, left to right: the reviewed checkbox, the name, the status
  letter, the counts. The status letter moves next to the counts so names line
  up. The open-in-editor icon shows only while the row is hovered or open
  (it is also in the file header, below).
- A binary file row shows `bin` in `tx2` instead of `+0 −0`.
- Hovering a file row shows its full path as a tooltip.
- **↑/↓** step through **visible** file rows only, in list order, skipping
  collapsed groups, and scroll the list to keep the row in view.
- The focused file stays focused when its group is collapsed: the body keeps
  showing it, and the collapsed heading takes the open-row tint so you can
  see where it is. ↑/↓ from there go to the nearest visible row before or
  after the group.
- `focused_file`'s fallback picks the **first visible** file in list order
  (not the first file git returned), so a collapsed `.harness/` file is never
  shown by default. If every file is hidden, it falls back to the first file
  in list order.
- The narrow accordion layout gets the same grouping, collapsing, binary
  marker and row order. Expanding a file still opens its body under its row.

### File header in the body (PR 1)

- In two-pane, the right column starts with a header bar for the focused
  file, outside the virtualized list (so it does not scroll away): the
  reviewed checkbox with the label `Viewed`, the status letter, the directory
  (dim) and **file name**, `+adds −dels` (or `bin`), the Markdown preview
  toggle for Markdown files, and the open-in-editor icon. For a rename it
  reads `old/path → new/path`.
- The body's own `FileHeader` row is no longer drawn for the focused file in
  two-pane or for an accordion body: the header bar or the list row above
  already names it. The `renamed from` / `renamed to` rows stay.
- Checking **Viewed** in the header does the same as the list checkbox: it
  marks the file reviewed and saves. It does not move focus to the next
  file.

### Hunk gaps (PR 1)

- Every place lines are hidden shows one row: `⋯ N lines hidden` (or
  `⋯ 1 line hidden`), followed by git's section heading when there is one
  (`⋯ 12 lines hidden   fn render_body_item`). This includes the lines
  before the first hunk (`⋯ 6 lines hidden` above line 7 in the mock). Lines
  after the last hunk get no marker (git does not say how many there are).
- The row is drawn at `diff_row_h()` like every other body item, with the
  `surface` background, and a hover state. Tooltip: `Show the hidden lines`.
- Clicking it reveals the whole gap: the hidden lines appear as context rows
  with their real line numbers, in both unified and split view, and the
  marker row is removed. Gaps are expanded one at a time; there is no
  "expand all".
- A gap stays expanded across diff refreshes while it still exists (same file,
  same first hidden line). When the diff changes so the gap no longer exists,
  the expansion is dropped silently.
- If the file cannot be read (deleted from the worktree since), the click
  does nothing and the marker stays. Untracked and deleted files have no gaps.
- Comments, selection, drag-select and double-click-to-edit work on revealed
  lines as on any context line. Expanding a gap clears an active line
  selection in that file (row indices shift).
- A gap that holds a line with a saved review comment starts expanded, so a
  comment is never hidden behind a marker (expansions are not saved, comments
  are). This applies after a restart, a refresh or a comment added elsewhere.

### Binary and image files (PR 1)

- `DiffFile` learns whether a file is binary: git's numstat `-` columns for
  tracked files, the existing NUL-byte check for untracked ones.
- Opening a binary **image** (`png`, `jpg`, `jpeg`, `gif`, `webp`, `bmp`,
  `ico`, case-insensitive) shows the image instead of rows, fitted to the
  body width and at most 360px tall (never scaled up), on `bg0`, under a
  caption `After · W × H · 214 KB` (or `Before`). Added: After only. Deleted:
  Before only. Modified or renamed: Before and After side by side, stacked
  when the body is narrower than `SPLIT_MIN_W`.
- Any other binary file shows one line: `Binary file not shown · 34 KB`.
  For a deleted one the size is the base version's.
- While the bytes load, the body shows `loading…` as rows do today. An image
  that fails to decode falls back to the binary line.
- Line comments, selection and edit-on-type do not apply to these bodies.
  The reviewed checkbox and open-in-editor still work.
- SVG is text in git and stays a text diff.

### Syntax highlighting (PR 2)

- Code in the body is coloured by language, with the same token colours the
  editor pane uses, for the curated languages the editor highlights
  (`curated_languages.rs`). Files in other languages stay as today.
- Added/removed row tints and the word-level emphasis stay; syntax colour
  replaces only the text colour. Context rows keep their dimmer look by
  drawing syntax colours at reduced opacity (0.75).
- Highlighting arrives after the rows: rows draw plain first, then recolour
  when highlighting is ready, so opening a file is never slower than today.
- Files over 20,000 lines on either side, or 1 MB, are not highlighted.

### Unchanged

- Unified/Split toggle and its width veto, base picker and its menu, push
  control, review bar, gutter comments, drag selection, double-click to edit,
  word emphasis, Markdown preview, the 50,000-line cap and its notice.
- What counts as a changed file and the totals in the header (`.harness/`
  files are still counted; they are collapsed, not hidden).

## Approach

### PR 1

**`crates/worktrees/src/git.rs`**

- `DiffFile` gains `pub binary: bool`. Set it in `merge_diff` when numstat's
  adds and dels columns are both `-`, and in `untracked_summary` from the
  existing `binary` check. Fix the other construction sites:
  `crates/harness-app/src/workspace/state/review.rs` (copy the field) and
  tests.
- New `pub fn file_bytes_at(&self, worktree: &Path, rev: &str, path: &str)
  -> Option<Vec<u8>>`: `git show <rev>:<path>` stdout as bytes, refusing a
  rev that fails `is_safe_ref`, capped at 20 MB. Check whether the runner
  returns stdout as `String`; if so add a bytes variant rather than going
  through UTF-8. This crate is Windows-checked in CI: keep it portable.

**`workspace/diff_rows.rs`**

- `DiffRow` gains `gap: Option<(u32, u32)>`: on a `HunkBreak` only, the
  first hidden new-side line and how many are hidden. The break's `number`
  stays `None`: `push_note` and the comment code key off `number` on every
  row, and a number on the marker would hang a note under it.
- `readable_diff_lines` computes the count from the hunk header: for the first hunk
  of a file, `new_start − 1`; for later hunks, `new_start − (new_no at the end
  of the previous hunk)`. It now emits a `HunkBreak` before the first hunk
  whenever the count is above 0 (today it is skipped unless there is a section
  heading). Deleted files (`+0,0`) and new files have no gap.
- New pure `fill_gap(rows: &[DiffRow], gap_ix: usize, new_text: &str) ->
  Option<Vec<DiffRow>>`: replace the `HunkBreak` at `gap_ix` with `Context`
  rows for its hidden lines taken from the worktree file's text, numbered
  from the break's `gap`. `None` when the file is shorter than the gap.
  The worktree file is the new side for both diff bases: `file_diff` runs
  `git diff <base> -- <path>`, base against the working tree.
  Then rerun nothing else (word emphasis is unaffected by context).
- New pure list model, used by both rendering and ↑/↓:

  ```rust
  pub(crate) enum ListEntry {
      Repo(String),
      Section { files: usize, adds: usize, dels: usize, collapsed: bool },
      Dir { path: String, files: usize, adds: usize, dels: usize, collapsed: bool },
      File { key: String, name: String },
  }
  pub(crate) fn file_list_entries(files: &[ListFile], collapsed: &dyn Fn(&str) -> bool)
      -> Vec<ListEntry>
  ```

  where `ListFile` is `(repo: Option<&str>, key, path, adds, dels)`. It does
  the grouping, ordering, `.harness/` section and collapsing. `collapsed`
  answers by group id (`<repo>/<dir>`, or `<repo>/.harness/` for the
  section), defaulting to collapsed for the section and expanded for
  directories.
- `step_diff_file` and `focused_file`'s fallback use `file_list_entries`:
  visible file entries in order, and `scroll_to_item(entry index)`, so the
  heading arithmetic in `step_diff_file` goes away.

**`workspace/ui/diff/files.rs`**

- `render_file_list` walks `file_list_entries` and draws repo headings,
  section and directory headings, and file rows. `append_diff_file_row`
  takes the display name instead of computing the dim-directory split, adds
  the full-path tooltip, the `bin` marker, the moved status letter, the
  indent, and the hover-only edit icon (a gpui `group` + `group_hover`).
- Group collapse state: a `HashMap<String, bool>` override map on
  `HarnessWorkspace` keyed by worktree key plus group id (`state/review.rs`
  or wherever `expanded` lives), initialised in `construct.rs`. Not saved.
- `render_focused_diff` draws the new file header bar above the body
  (`render_diff_file_header` in a new `ui/diff/file_header.rs`), and
  dispatches binary files to the binary/image body.

**`workspace/ui/diff/body.rs`**

- Skip the `FileHeader` row when building items for a single-file body.
- Draw `HunkBreak` as the `⋯ N lines hidden` row with its click handler.
  Breaks with no gap (a later hunk that touches the previous one with a
  section heading) keep today's rule plus heading.
- Gap expansion: `expanded_gaps: HashMap<String /*file key*/,
  BTreeSet<u32 /*first hidden line*/>>` on `HarnessWorkspace`. A click inserts
  the gap and, off the UI thread, reads the worktree file
  (`worktree.join(rel)`), applies `fill_gap` for every expanded gap of that
  file, and replaces the file's `FileRows::Ready` entry (checking `diff_gen`
  as `parsed_rows` does). `parsed_rows` applies the same expansions after
  every fetch, so they survive refreshes; gaps that no longer exist are
  removed from the set. Clear `diff_selection` for that file on expansion.
  Gaps holding a line with a saved comment (`self.review` for that file) are
  treated as expanded without being in the set.
- Binary body: new `render_binary_body` (in a new `ui/diff/binary.rs`). It
  fetches bytes off-thread (new side: `std::fs::read(worktree.join(rel))`;
  old side: `file_bytes_at(base, old path)`), caches them per file in a cache
  cleared with `row_cache`, decodes images with gpui's `Image` /
  `ImageSource` (`img(Arc<Image>)`) and reads dimensions from the decoded
  image.

**`workspace/ui/diff/header.rs`**

- `render_diff_header` drops its first row, moves `review_overview_button`
  into the right group, sets the base button tooltip, and simplifies the
  `Changed files` label to always show `d/total reviewed`.

**`CHANGELOG.md`**: an Unreleased line for PR 1.

### PR 2: syntax highlighting

- Get the registry from `crate::workspace_host::app_state(cx).languages` (the
  registry the editor uses, with the curated languages registered), and the
  syntax theme from the active zed theme (`harness_zed_theme.rs` builds it from
  `HarnessTheme` tokens).
- Per file, off the UI thread after rows are ready: resolve the language with
  `load_language_for_file_path`; read the **whole** new-side text (worktree
  file) and old-side text (`file_bytes_at`, as UTF-8) so tree-sitter parses
  real files, not hunk fragments; run `Language::highlight_text` over each
  side; split the runs into per-line ranges.
- Store per row `syntax: Vec<(Range<usize>, HighlightId)>` (new side for
  `Added`/`Context`, old side for `Removed`) in a parallel cache keyed like
  `row_cache`, cleared with it and checked against `diff_gen`.
- `diff_line_text` merges syntax colours (`HighlightId::style(&syntax_theme)`)
  with the existing emphasis background highlights into one `StyledText`.
- Confirm `highlight_text`'s `HighlightSource` accepts the text type used
  (`&str` or `Rope`) at the pinned zed rev before writing the code.
- `CHANGELOG.md`: an Unreleased line for PR 2.

## Decisions

- **Scope: items 1 to 5 and 7 in PR 1, syntax highlighting in PR 2.**
  *Assumption.* The ticket asked for mocks and no fixed list; this is the
  list the screenshot supports. Highlighting needs the editor's language
  registry, whole-file reads for both sides and a merge with word emphasis,
  so it is its own PR. Listed in open questions.
- **Flat directory groups, not a nested folder tree.** *Assumption.* The list
  is ~300px wide; a tree's indentation would cut names again, and deep
  factory paths (`.harness/factory/run-1795/spec-1/`) would take five
  levels. A heading per directory shows the full path once and short names
  under it. Listed in open questions.
- **`.harness/` files are collapsed into one section, not hidden.**
  *Assumption.* They are openOrchestra's own files (the factory treats them
  as "ours" in `verify_left_changes`), but proof screenshots live there and
  may be worth reviewing, and the header totals still count them. Listed in
  open questions.
- **Collapse state is not saved to disk.** *Assumption.* The default
  (`.harness/` collapsed, the rest expanded) is right on a fresh start.
- **Gap expansion reveals the whole gap in one click**, read from the
  worktree file, no "20 more lines" steps and no expand-all. *Assumption*,
  for one row per marker and the least new state.
- **A gap holding a commented line starts expanded.** *Assumption*, so a
  saved comment is never hidden after a restart or refresh.
- **No marker after the last hunk.** *Assumption*; knowing the count needs a
  file read before the user asks for it.
- **The branch row is removed in the Diff tab too**, with the branch moved
  into the base button tooltip. *Assumption*; the title bar already shows
  the branch.
- **Image previews show Before and After for modified images.**
  *Assumption*, at one `git show` per opened image.
- **Image extensions only for preview; SVG stays a text diff.**
  *Assumption.*
- **The open-in-editor icon on list rows shows only on hover or for the open
  row.** *Assumption*; it is in the new file header bar.
- **The status letter moves to the right of the name.** *Assumption*, so
  file names align at one indent.
- **Context rows keep a dimmer look under syntax highlighting (PR 2).**
  *Assumption.*
- App text follows the app text style: no em-dashes, no Oxford commas.

## Validation

### PR 1

- [ ] The `REVIEW <branch>` / `DIFF <branch>` row is gone in the dock and in
      a Diff tab. Overview sits in the controls row and opens the overview.
      The base button tooltip reads `Comparing <branch> with <base>. Click to
      change`.
- [ ] `Changed files` reads `0/N reviewed` before any file is checked.
- [ ] With a task like the screenshot's sandbox one: root files such as
      `index.html` at the top, other folders as groups (for example a
      `.claude/` group with `settings.local.json`), a collapsed
      `▸ .harness/  16 files  +… −0` section at the bottom. Expanding it shows
      directory groups relative to `.harness/`, and every `prompt.md` and
      `result.json` sits under a heading that names its run and stage.
- [ ] The body opens on `index.html` by default, not on a `.harness/` file.
- [ ] Directory headings collapse and expand; collapsed headings show count
      and totals. State survives a diff refresh and a switch to another task
      and back, and resets on app restart.
- [ ] ↑/↓ skip collapsed groups and keep the row in view; collapsing the
      group of the focused file keeps the body on it and tints its heading.
- [ ] Multi-repo task: repo headings with directory groups and a `.harness/`
      section inside each repo; ↑/↓ cross repos in order.
- [ ] Narrow accordion layout shows the same grouping, binary marker and
      collapse; expanding a file opens its body under its row with no
      duplicate file-name row inside the body.
- [ ] Long directory paths middle-ellipsize with the full path in the
      tooltip; file rows show their full path in a tooltip.
- [ ] The file header bar shows Viewed, status, path, counts, Markdown toggle
      (Markdown files only) and open-in-editor; Viewed and the list checkbox
      stay in sync and persist.
- [ ] A hunk gap reads `⋯ N lines hidden` with the right N (check against
      the hunk headers in `git diff`), with the section heading when git
      gives one; lines before the first hunk get a marker; nothing after the
      last hunk.
- [ ] Clicking a marker reveals exactly the hidden lines with correct line
      numbers, in unified and split view; comments can be added on them; the
      expansion survives a diff refresh and drops when the gap disappears.
- [ ] Every body item, including the gap marker, is drawn at `diff_row_h()`.
- [ ] PNG rows show `bin`; an added PNG shows `After · W × H · N KB` and the
      image; a modified one shows Before and After; a deleted one Before; a
      non-image binary shows `Binary file not shown · N KB`; a corrupt image
      falls back to that line.
- [ ] Unit tests: `readable_diff_lines` gap counts (first hunk, middle hunks,
      adjacent hunks, new and deleted files); `fill_gap` (numbers, text,
      short file → `None`); `file_list_entries` (root files first, sorted
      groups, `.harness/` section last and collapsed by default, multi-repo,
      collapsed groups hide files); `merge_diff` and `untracked_summary` set
      `binary`; ↑/↓ order over visible files.
- [ ] `CHANGELOG.md` has an Unreleased line. App text has no em-dashes or
      Oxford commas.
- [ ] Build, clippy and tests pass from `crates/harness-app` (the root
      workspace build skips it) and for `crates/worktrees`. Do not run
      `cargo fmt` on harness-app.
- [ ] Checked visually in an isolated scratch app (scratch .app, HOME and
      TMUX_TMPDIR), never the user's running Dev app, with screenshots of the
      dock two-pane, the narrow accordion, split view and an image file.

### PR 2

- [ ] Rust, TypeScript, JSON, CSS, Python and Markdown files show syntax
      colours matching the editor; an unknown extension shows today's plain
      colours.
- [ ] Added/removed tints and word emphasis still show on highlighted rows;
      context rows read dimmer than changed rows.
- [ ] Rows appear as fast as before; colours arrive after. A file over the
      size limits is not highlighted and stays responsive.
- [ ] A removed line is coloured from the old file, an added line from the
      new file (check a line inside a multi-line string or comment that
      starts outside the hunk).
- [ ] `CHANGELOG.md` line, build, clippy, tests and visual check as for
      PR 1.
