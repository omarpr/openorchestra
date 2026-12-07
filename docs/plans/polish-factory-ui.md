# Plan: polish the Factory view

Spec: [`docs/specs/polish-factory-ui.md`](../specs/polish-factory-ui.md)
(approved: graph A with fix stages tucked under their parent, a List view as a
second way to show the pipeline, header A, a labelled result grid, tabs A, and
Enter and Shift+Enter in the reply boxes; the Workflows page keeps its boxes
and layout).

The requester asked for three pull requests. This plan keeps spec PR 2 and
spec PR 3 whole and cuts spec PR 1 in two: item 1 is the tidy graph (layout
crate, a per-caller graph style, new routes, boxes and badges) and item 2 is
the List view (the switch, its pref and the rail with the pane split). Each
half is a full review on its own, and item 1 ships the new graph without a
switch that has nothing behind it. If the requester prefers three, items 1
and 2 can be built as one pull request in the same order.

Each item builds only on the ones before it and leaves the app working if no
later item is ever built.

## Rules for every item

- Add a `CHANGELOG.md` Unreleased line for the item's user-visible change.
- App text has no em-dashes and no Oxford commas.
- Build, clippy and tests pass from `crates/harness-app` (the root workspace
  build skips that crate, so a green root build proves nothing) and, when it
  changes, from `crates/factory`. Do not run `cargo fmt` on harness-app: the
  crate is not fmt-clean.
- `crates/factory` is checked on Windows in CI: keep it portable (pure Rust,
  no platform paths).
- Do the visual check in an isolated scratch app (its own .app, `HOME` and a
  short `TMUX_TMPDIR`, `TMUX` unset), never the user's running Dev app. Use a
  Request to Ready PR run with fix loops at self_review, sync_base and
  monitor_ci (like OO-5) and take screenshots, dark and light theme, of what
  the item changes.
- The spec's **Unchanged** list stays unchanged: the Workflows page graph,
  the footer's buttons, the review and questions cards, run controls, the
  skill card, the mark-done question and the conductor clearance.

## Items

### 1. Tidy pipeline graph: tucked fix stages, smaller boxes, no shrinking (spec PR 1, part 1)

**Goal.** The run graph in every run pane (a task's Factory tab and the
Factories page) fits OO-5's 13 stages in a 1280 px pane at full size. Fix
stages sit under their parent with short down and up routes and a `max N`
pill, boxes are 108 × 40, done boxes show only their time and repeats get a
`×N` badge. The Workflows page graph is unchanged.

**Work.**

- `crates/factory/src/layout.rs`: `Layout` gains `pub tucked: Vec<(String,
  String)>` (stage, parent), empty from `layout()`. New `pub fn
  tuck_fix_stages(l: &mut Layout)`: a node S other than the start, reached
  from the start, whose every edge out (self-loops aside) goes to the same
  stage P as `EdgeKind::Back`, moves to P's column in the first free row
  below P; two under one P stack. Then drop empty columns, renumber and
  recompute `columns` and `rows`. Since `layout()` classes every route out of
  an unreachable stage as Back, reachability is checked explicitly so an
  unreachable stage keeps its own column. Fix the struct literal in
  `layout()` and any test literal. Unit tests on the Ready PR blueprint: 10
  columns, code_review_fixes, resolve_conflicts and ci_fixes in row 1 under
  self_review, sync_base and monitor_ci, every other stage in row 0; an
  unreachable fixer is not tucked; two fixers under one parent stack.
- `crates/harness-app/src/workspace/ui/factory_graph.rs`:
  - A per-caller `GraphStyle { box_w, box_h, col_gap, max_gap_stretch,
    row_gap, min_scale }` replaces the `BOX_W`/`BOX_H`/`COL_GAP`/
    `MAX_GAP_STRETCH`/`ROW_GAP`/`MIN_SCALE` constants. `GraphStyle::RUN` is
    (108, 40, 16, 3.0, 40, 1.0); `GraphStyle::WORKFLOW` is today's (150, 46,
    50, 3.0, 30, 1.0). `graph_geometry` takes a style and
    `graph_geometry_floored` folds into it. `workflows_view.rs` passes
    `WORKFLOW` and drops `GRAPH_MIN_SCALE`, so its output is unchanged.
  - Tucked boxes: a box on a row below the main row widens to fit its name,
    up to 232 px, when the cell to its right on that row is empty.
  - Fix loops: for the edge pair between a tucked stage and its parent, a
    straight down route from the parent's bottom and an up route beside it,
    no lanes, and an `EdgePath` pill origin to their right carrying `max N`
    (`edge_label`'s cap, extra rounds included) with the tooltip `Fix rounds:
    up to N` then the route's `when`. A feedback or retry self-loop keeps its
    arc above the box with `feedback` or `retry` beside the arc, not on the
    line. Any other route into a tucked stage (verify → code_review_fixes)
    curves into that box's right side. No label sits on a line.
  - A second forward stage in one column after tucking (a branch) takes its
    own row below the tucked row.
  - `stage_box` gains an optional `×N` badge (top right, 16 px high, tx1 on
    surface, border in the stage's colour, tooltip `N attempts`) and an
    optional status line (`None` for not reached, which also dims the name).
    Name 12 px semibold and status 11 px, both cut with an ellipsis. The
    Workflows page passes no badge and keeps its look.
  - Tests: the existing geometry tests move to an explicit style so their
    assertions stay as they are: the `geometry`/`labelled` helpers use
    `GraphStyle { min_scale: 0.8, ..WORKFLOW }`, `a_narrow_graph_stops_
    shrinking_at_0_8` keeps testing the floor through that style and
    `a_floor_of_1_0_keeps_full_size_boxes_and_scrolls` uses `WORKFLOW`. New
    tests with `RUN` on the tucked Ready PR layout: at 1260 px (a 1280 px
    pane) it fits at scale 1.0 with no route crossing a box or a pill; at
    900 px it stays at 1.0 and is wider than the pane; fix-loop pills sit right of their loops;
    tucked boxes are 140 px wide when their right cell is empty; the verify
    → code_review_fixes route ends on that box's right side.
- `crates/harness-app/src/workspace/ui/factory_run_render.rs`:
  `render_factory_run` applies `tuck_fix_stages` after `with_loose_stages`
  (inside the `graph_layout` memo closure in `factory_load.rs` or right after
  it, before `hide_untaken_skips`) and passes `GraphStyle::RUN`. The box's
  tooltip (`stage_about`) starts with the full name and status line when
  either is cut. The scroll bar and reveal of the open stage work as today.
- `crates/harness-app/src/workspace/factory_board.rs`: `stage_status`
  (used only by the run graph) drops `Done · ` and the attempts part: a done
  stage shows its time (`8m`, `2h 15m`), others keep their words (`Running ·
  41m`, `Needs you`, `Needs approval`, `Failed`, `Stopped`, `Paused`), not
  reached gives no line. A small `stage_attempts(run, stage) -> usize` feeds
  the badge. Update the `stage_status` tests.

**Done when.**

- An OO-5 style run in a 1280 px pane shows all 13 stages at full size, with
  no sideways scroll and no route crossing a box or a label.
- code_review_fixes, resolve_conflicts and ci_fixes sit under self_review,
  sync_base and monitor_ci, with `max N` pills beside their loops;
  code_review_fixes and resolve_conflicts widen to 140 px and ci_fixes stays
  108 px; feedback arcs carry `feedback` beside them.
- Done boxes show only their time; stages run more than once show `×N` with
  an `N attempts` tooltip; a long name or `Running · 41m` is cut with an
  ellipsis and shown whole in the tooltip.
- Every stage state (running, paused, waiting, approval, failed, stopped,
  done, not reached, open) has its look; screenshots of each.
- A too-narrow pane scrolls the graph at full size and reveals the open
  stage.
- Click, double-click, tooltips and Show skip routes work as before.
- The Workflows page graph looks as before (screenshot) and its geometry
  tests pass with unchanged assertions.
- `tuck_fix_stages` and the new geometry tests pass; changelog line, build,
  clippy and tests from `crates/harness-app` and `crates/factory`.

**Files.** `crates/factory/src/layout.rs`, `crates/factory/src/lib.rs` (if
the new fn needs re-exporting),
`crates/harness-app/src/workspace/ui/factory_graph.rs`,
`crates/harness-app/src/workspace/ui/factory_run_render.rs`,
`crates/harness-app/src/workspace/ui/workflows_view.rs`,
`crates/harness-app/src/workspace/factory_load.rs`,
`crates/harness-app/src/workspace/factory_board.rs`, `CHANGELOG.md`.

### 2. List view: a stage rail beside the record (spec PR 1, part 2)

**Goal.** A `Graph | List` switch at the right of the PIPELINE heading. List
view puts the pipeline in a 264 px rail on the left and gives the record and
footer the rest of the width. The choice is app-wide, kept across restarts,
and Graph is the default.

**Work.**

- `crates/harness-app/src/workspace/prefs.rs`: `factory_stage_view:
  StageView { Graph, List }`, `#[serde(default)]` Graph, saved when the
  switch changes. Test that an old prefs file loads as Graph and List round
  trips.
- `crates/harness-app/src/workspace/ui/factory_run_render.rs`:
  - The switch: two segments after **Show skip routes** in the PIPELINE
    heading; List's tooltip `Show the stages as a list beside the record`.
  - In List view `render_factory_run` lays out the header, skill card and
    mark-done question above, then a row: the rail (264 px, bg1, a right
    border) and a column holding the record (its own scroll) and the footer
    under it. The rail's top row is `PIPELINE · 13 OF 13` and the switch;
    **Show skip routes** is not shown.
  - New `render_stage_rail`: one 32 px row per stage in layout order from the
    tucked layout (main stages by column, each tucked stage right under its
    parent indented 24 px with `↻`, a branch row stage after its column, not
    indented). A row has a 14 px state dot (green tick done, accent with
    today's breathing glow running, amber waiting, red failed or stopped,
    hollow not reached), the name (12.5 px, ellipsis), the `×N` badge from
    item 1, and the status line on the right (tx2 when done, the state's
    colour otherwise). Waiting rows have an amber wash; the open stage's row
    has the surface fill and a 2 px tx0 bar on its left; not reached rows
    have a dim name and no status. Same click, double-click and `stage_about`
    tooltips as the boxes. Rows are buttons labelled with the stage,
    `selected` on the open one, and ↑/↓ move between rows when one has focus.
  - Below 640 px of `factory_graph_width` the Graph view is drawn and the
    List segment is disabled with the tooltip `Needs a wider pane`; the saved
    choice is kept.
- `crates/harness-app/src/workspace/ui/factory_view.rs`: `RunPane` gains the
  rail's `ScrollHandle`, revealed on the open stage when a run is chosen
  (alongside today's graph reveal).
- A pure helper for the rail's row order (stage, indent) from a tucked
  `Layout`, unit tested on the Ready PR layout and on a layout with a branch.

**Done when.**

- The switch shows List view: header above, the rail on the left with the
  tucked stages indented under their parents, the record and footer on the
  right; Show skip routes is hidden.
- In List view click, double-click, tooltips and ↑/↓ work on rows, and the
  rail is scrolled to the open stage when a run is chosen.
- Every stage state has its look in the rail (screenshots).
- The choice survives a restart and applies to every run pane; a pane under
  640 px shows Graph with List disabled and its tooltip.
- Row order and prefs unit tests pass; changelog line, build, clippy and
  tests from `crates/harness-app`.

**Files.** `crates/harness-app/src/workspace/prefs.rs`,
`crates/harness-app/src/workspace/ui/factory_run_render.rs`,
`crates/harness-app/src/workspace/ui/factory_view.rs`, `CHANGELOG.md`.

### 3. Compact header, labelled result, quieter attempt line and Enter in reply boxes (spec PR 2)

**Goal.** The run header drops to three rows with chips and a one-line
request. A Done result reads as a labelled grid. The attempt line stops
saying `no corrections · no nudges`. Enter sends and Shift+Enter starts a
new line in the Answer, Feedback and Other… boxes.

**Work.**

- `ui/factory_run_render.rs` `render_factory_header`: row 1 unchanged. Row 2
  is chips (`surface` fill, tx1, 11.5 px, wrapping): repo; workflow; start
  and duration in one chip (`Dec 6, 4:52pm · 12h 15m`, or `· running 7h
  9m`); the permissions level (`Guarded`, tooltip `Guarded permissions`);
  then the verify words, `risk high` amber as today, `risk medium` neutral,
  `proof ✓` green. Row 3: `Request` (11 px semibold tx2), the request on one
  line with an ellipsis and `Show all`, which expands it in place (today's
  240 px scroll box, reusing `pane.request_expanded`) and becomes `Show
  less`. No request, no row 3. The workflow note stays under it.
- `workspace/factory_board.rs`: `result_fields(bp, run, index) ->
  Option<Vec<(String, String)>>` (label, Markdown), `None` for non-Done
  results, shared with `result_markdown` so Copy and the reader (Expand) are
  unchanged and keep `next`. `summary` joins `RESULT_LEAD` after `commit`,
  `failures` stays last, `next` is left out of the fields. Unit tests on
  order, the missing `next`, and that `result_markdown` output is unchanged.
- `ui/factory_record.rs`: a Done result renders as a grid, field names in a
  76 px column (12 px, tx2, first letter capitalised) and values as Markdown
  (one cached entity per attempt and field). A value taller than three lines
  is cut there with `Show all`/`Show less` under it, toggled per field in a
  `HashSet<(usize, String)>` on `RunPane`. Plans' `items` and `coverage`
  tables keep today's rendering in the value column. Ask, Fail and no-result
  texts stay as today.
- Attempt line: the corrections and nudges parts are skipped when zero;
  `1 correction` and `2 nudges` still show, highlighted as today. Unit test
  the line text.
- Reply boxes, in `render_factory_footer`'s answer and feedback boxes and
  `render_factory_questions`' Other… box, following `ui/workflows_chat.rs`
  (the message box near line 1106): `.on_action(menu::Confirm)` on the box's
  wrapper calls what its button does (`factory_send_from_view` with `answer`
  true for Answer and false for Feedback; `factory_send_answers_from_view`
  for Other… only when Send answers is shown and enabled), and does nothing
  when that button is disabled (blank box keeps its text). Enter never
  approves. An `on_key_down` turns a plain Shift+Enter into `Newline` on the
  box's editor and stops it. Enter during input method composition finishes
  the composition and does not send. The hint `Enter sends · Shift+Enter for
  a new line` (12 px, tx2) sits left of the buttons under the Answer and
  Feedback boxes. `note_editor` in `factory_view.rs` changes only if the
  wrapper needs a key context.

**Done when.**

- The header is three rows with chips; Show all and Show less work; a run
  with no request has no request row; risk and proof colours as above.
- A Done result shows labelled rows with summary after the lead fields and no
  `next`; long values are cut at three lines with a working Show all; Copy
  and the reader still include everything.
- The attempt line hides zero corrections and zero nudges.
- In the Answer box Enter sends the answer and Shift+Enter adds a new line;
  the same in the Feedback box with Send feedback; Enter in a blank box does
  nothing; Enter never approves; Enter during composition does not send.
- Enter in an Other… box sends the answers only when Send answers is
  enabled.
- The hint shows under both boxes.
- Unit tests pass; changelog line, build, clippy and tests from
  `crates/harness-app`; screenshots dark and light.

**Files.** `crates/harness-app/src/workspace/ui/factory_run_render.rs`,
`crates/harness-app/src/workspace/factory_board.rs`,
`crates/harness-app/src/workspace/ui/factory_record.rs`,
`crates/harness-app/src/workspace/ui/factory_view.rs`, `CHANGELOG.md`.

### 4. Fold finished stage tabs into one chip (spec PR 3)

**Goal.** In a task member pane, finished stage tabs stop filling the strip:
they fold into a `✓ N finished ▾` chip after the pinned tabs, whose menu
shows and activates one or closes them all.

**Work.**

- `workspace/factory.rs`: `folded_stage_tabs(pane) -> Vec<(u64,
  FoldedTab { stage, attempt_no: Option<u32>, took_secs: Option<u64> })>`:
  tabs whose saved title is a ticked stage title (`is_stage_tab_title` with
  the `✓ ` prefix that `retitle_factory_tabs` sets, so it works after a
  restart with the run not loaded), not active, in tab order, enriched from
  the factory board attempt with the same `tab_id` when there is one. Unit
  tests: ticked tabs fold, the active one does not, unticked stage tabs of a
  running run never fold, enrichment is left out when the run is not loaded,
  `#2` only when the run has more than one attempt of the stage.
- `ui/center.rs` `render_center`: split `scrolled` into drawn and folded,
  render the chip right after the pinned tabs when there is at least one
  folded tab (N counts the tabs folded now), and keep `scroll_to_item`
  indices on the drawn list. The chip opens a menu built from the tab menu's
  rows (`tab_menu_row`): one row per folded tab with the agent icon as the
  strip draws it, the stage (`self_review #2` when needed) and the duration
  when known; a divider; `Close finished tabs`, which closes each folded tab
  the way its × does. Picking a row activates the tab; it is drawn at its
  own place while active and folds again once another tab is active.
- Panes with no factory tabs show no chip. The tab context menu, drag
  reordering and `+` are unchanged. Open terminal, Open task and
  double-clicking a stage reach folded tabs as today (they stay open).

**Done when.**

- A finished run's member pane shows Factory, `✓ N finished ▾` and the
  task's own tabs; picking a row shows and activates that tab, the count
  drops by one while it is shown, and it folds again when another is active.
- After a restart with the run no longer loaded, ticked stage tabs still
  fold.
- Close finished tabs closes only finished stage tabs.
- Open terminal and Open task still reach folded tabs.
- Unit tests pass; changelog line, build, clippy and tests from
  `crates/harness-app`; screenshots dark and light.

**Files.** `crates/harness-app/src/workspace/factory.rs`,
`crates/harness-app/src/workspace/ui/center.rs`, `CHANGELOG.md`.

## Coverage

| Requirement (spec) | Items |
| --- | --- |
| Behavior PR 1: fix stages tuck under their parent, stack, empty columns close up | 1 |
| Behavior PR 1: boxes 108 × 40, 16 px gaps stretching to 48, 40 px rows, ellipsis, look by state | 1 |
| Behavior PR 1: tucked or branch box widens up to 232 px when its right cell is empty | 1 |
| Behavior PR 1: status line shows time when done, no attempts part, none when not reached | 1 |
| Behavior PR 1: `×N` badge with `N attempts` tooltip | 1 |
| Behavior PR 1: tooltip starts with full name and status when cut | 1 |
| Behavior PR 1: fix loops down and up with a `max N` pill; self-loop labels beside the arc; other routes into a tucked stage end on its right; no label on a line | 1 |
| Behavior PR 1: branch stages on their own row below the tucked row | 1 |
| Behavior PR 1: skip routes hidden unless Show skip routes | 1 |
| Behavior PR 1: no shrinking, full size, scrolls with reveal of the open stage | 1 |
| Behavior PR 1: click, double-click, roles and labels as today | 1 |
| Behavior PR 1: `Graph | List` switch after Show skip routes, List tooltip | 2 |
| Behavior PR 1: view choice app-wide, kept across restarts, Graph default | 2 |
| Behavior PR 1: List view keeps header, skill card and mark-done above; 264 px rail left, record and footer right | 2 |
| Behavior PR 1: rail top row, Show skip routes hidden, 32 px rows in layout order with tucked stages indented and `↻` | 2 |
| Behavior PR 1: rail row looks by state (dot, name, badge, status, waiting wash, open bar, not reached dim) | 2 |
| Behavior PR 1: rail scrolls and is revealed on the open stage | 2 |
| Behavior PR 1: rail rows click, double-click, tooltip, buttons, `selected`, ↑/↓ | 2 |
| Behavior PR 1: below 640 px List falls back to Graph, segment disabled with tooltip | 2 |
| Behavior PR 2: header chips row, one-line request, Show all/Show less, no row without a request, note under it | 3 |
| Behavior PR 2: Done result as a labelled grid, order, no `next`, three-line cut with Show all, plan tables kept, other results as today | 3 |
| Behavior PR 2: Copy and the reader still give everything | 3 |
| Behavior PR 2: attempt line hides zero corrections and nudges | 3 |
| Behavior PR 2: Enter sends in Answer and Feedback, Shift+Enter new line | 3 |
| Behavior PR 2: Enter in Other… sends answers only when enabled | 3 |
| Behavior PR 2: Enter does nothing when the button is disabled; composition does not send; never approves | 3 |
| Behavior PR 2: hint `Enter sends · Shift+Enter for a new line` | 3 |
| Behavior PR 3: finished, non-active stage tabs fold, from the ticked saved title | 4 |
| Behavior PR 3: `✓ N finished ▾` chip after the pinned tabs, N counts folded now | 4 |
| Behavior PR 3: chip menu rows (icon, stage, `#N`, duration), divider, Close finished tabs | 4 |
| Behavior PR 3: picking a row activates it, it folds again when another is active | 4 |
| Behavior PR 3: Close finished tabs closes only folded tabs; running tabs never fold | 4 |
| Behavior PR 3: Open terminal, Open task and double-click reach folded tabs | 4 |
| Behavior PR 3: no chip without factory tabs; tab menu, drag and `+` unchanged | 4 |
| Unchanged: Workflows graph, footer buttons, review and questions cards, run controls, skill card, mark-done question, conductor clearance | 1, 2, 3, 4 |
| Decision: graph A, tidy boxes with tucked fix stages | 1 |
| Decision: the Workflows page keeps its boxes and layout | 1 |
| Decision: tabs A, fold finished stage tabs into one chip | 4 |
| Decision: header A, chips and a one-line request | 3 |
| Decision: all four areas as three PRs (built as four items: spec PR 1 cut in two; items 1 and 2 can be built as one) | 1, 2, 3, 4 |
| Decision: the stage rail is a secondary view | 2 |
| Decision: fix Enter and Shift+Enter in the reply boxes | 3 |
| Assumption: the rail is a List view behind a `Graph | List` switch, Graph default | 2 |
| Assumption: the view choice is app-wide and kept in Prefs | 2 |
| Assumption: List view rides with the graph (spec PR 1; here item 2, right after the graph) | 2 |
| Assumption: below 640 px List falls back to Graph | 2 |
| Assumption: the graph never shrinks and scrolls at full size | 1 |
| Assumption: attempt counts move to a `×N` badge in both views; status drops `Done ·` and attempts | 1, 2 |
| Assumption: Enter sends, Shift+Enter new line, Feedback never approves | 3 |
| Assumption: the Enter fix rides with the header and result work | 3 |
| Assumption: `next` dropped from the grid only | 3 |
| Assumption: `risk medium` neutral, `risk high` amber, `proof ✓` green | 3 |
| Assumption: folded tabs stay open | 4 |
| Assumption: no em-dashes or Oxford commas in new app text | 1, 2, 3, 4 |
| Validation PR 1: OO-5 at 1280 px, 13 stages, no scroll, no crossings | 1 |
| Validation PR 1: fix stages under their parents with `max N` pills | 1 |
| Validation PR 1: done boxes time only, `×N`, ellipsis with full tooltip | 1 |
| Validation PR 1: every stage state has its look in both views | 1, 2 |
| Validation PR 1: narrow pane scrolls at full size and reveals the open stage | 1 |
| Validation PR 1: click, double-click, tooltips and Show skip routes as before | 1 |
| Validation PR 1: Workflows graph unchanged, its geometry tests pass | 1 |
| Validation PR 1: switch shows List view with indented tucked stages, record and footer right, skip routes hidden | 2 |
| Validation PR 1: List rows click, double-click, tooltips, ↑/↓, rail revealed on the open stage | 2 |
| Validation PR 1: choice survives restart, applies to every pane, under 640 px Graph with List disabled | 2 |
| Validation PR 1: `tuck_fix_stages` (with an unreachable stage) and geometry unit tests | 1 |
| Validation PR 2: header three rows with chips, Show all/Show less, no request row without a request | 3 |
| Validation PR 2: labelled result rows, no `next`, three-line cut, Copy and reader complete | 3 |
| Validation PR 2: attempt line hides zeros | 3 |
| Validation PR 2: Enter and Shift+Enter in Answer and Feedback, blank box does nothing | 3 |
| Validation PR 2: Enter in Other… only when Send answers is enabled | 3 |
| Validation PR 2: Enter never approves, composition does not send | 3 |
| Validation PR 2: hint under both boxes | 3 |
| Validation PR 3: ticked tabs fold after a restart with the run not loaded | 4 |
| Validation PR 3: chip, picking a row, folding again | 4 |
| Validation PR 3: Close finished tabs closes only finished stage tabs | 4 |
| Validation PR 3: Open terminal and Open task reach folded tabs | 4 |
| Validation all: light theme reads correctly for every changed part | 1, 2, 3, 4 |
| Validation all: `cargo test` and `cargo clippy` from `crates/harness-app` and `crates/factory`; a CHANGELOG line per PR | 1, 2, 3, 4 |
