# Polish the Factory view

## Problem

The requester: "Is there anything we can do to polish the factory UI? At
some points it can get very contested. Can you check that out? Give me some
ideas in mocks."

"Contested" is read as crowded. The screenshot is the OO-5 run (Request to
Ready PR, 13 stages, fix loops at self_review, sync_base and monitor_ci) in
a task's Factory tab. Four things crowd it, from top to bottom:

1. **Stage tabs.** Every attempt opens an `<agent> · <stage>` tab
   (`stage_tab_titles` in `workspace/factory.rs`). Finished ones stay open
   with a tick, so a long run fills the strip with
   `✓ Antigravity · self_review`, `✓ Claude · code_review_fixes`, and so on.
   The strip just scrolls sideways (`ui/center.rs`); only Factory is pinned.
2. **Run header** (`render_factory_header` in `ui/factory_run_render.rs`).
   Five rows: title, a dot-separated meta line, `REQUEST`, two lines of
   request, `Show full request`. About 130 px before the graph starts.
3. **Pipeline graph** (`ui/factory_graph.rs`, drawn by
   `render_factory_graph`). 10 columns of 150 px boxes with 50 px gaps need
   1970 px. Narrower panes shrink it to the 0.8 floor (names at 10.4 px,
   status at 8.8 px, `Done · 18m · 2 attempts` truncated), then it scrolls
   sideways: in a 1280 px pane monitor_ci, handoff and ci_fixes are off
   screen. The fix stages sit in the main grid, so their routes back go
   round the outside in lanes and cross: self_review ⇄ code_review_fixes
   over the top, resolve_conflicts → sync_base underneath, monitor_ci ⇄
   ci_fixes. Labels like `fixes · max 2` sit on the lines.
4. **Stage result** (`ui/factory_record.rs`, `result_markdown` in
   `workspace/factory_board.rs`). One block of bold-keyed prose:
   `checks`, `summary`, `next`. `next` repeats the attempt line's
   `done → monitor_ci`; the attempt line also always says
   `no corrections · no nudges`.

## Mocks

Visual mocks (dark theme, the app's real colours, the OO-5 run) are on a
private design canvas; its link is in this stage's result, not here. Its
artboards: **Today** (a 1280 px pane), **Recommended set**, **Pipeline graph
options A and B**, **Option C, stage rail** and **Tabs, header and result
options**. The text below is the reference; the canvas shows the look.

### Graph options

- **A · Tidy boxes.** Keep boxes, 108 × 40 at full size. Fix stages move
  under the stage they return to, so nothing crosses. `Done ·` is dropped
  (green says it), repeats become a `×2` badge on the box corner, caps
  become `max 2` pills beside their loop. Fits 1232 px at 1.0.
- **B · Metro line (recommended).** Stages are stops on one line: name and
  time above each stop, fix stages hanging under the stop they return to,
  a short down/up pair of routes between them with the cap pill beside it.
  Ten stops need about 1160 px at full size; nothing scales.
- **C · Stage rail.** No graph by default: a 292 px list of stages down
  the left (fix stages indented under their parent, `×2` badges, times on
  the right) with the record beside it, and a `List | Map` switch for the
  graph. Biggest change; the record gets the most room.

```
B, OO-5 finished (ci_fixes open, handoff waiting)

 triage  spec   plan  implement self_review  verify  sync_base create_pr monitor_ci handoff
   1m    15m     5m    2h 15m   8m · 2 att.  8h 12m  1s · 2 at.   27s    18m · 2 at. Needs you
   ●──────●──────●──────●──────────●──────────●─────────●─────────●─────────●─────────◉
          ◡       ◡               ↓ ↑        ╱         ↓ ↑                 ↓ ↑
       feedback feedback    max 2 ↓ ↑      ╱    max 2 ↓ ↑           max 3 ↓ ↑
                                   ●  ←───┘             ●                   ◎
                          code_review_fixes    resolve_conflicts         ci_fixes
                                  4m                   3m                   5m
```

### Stage tab options

- **A · Fold finished stage tabs (recommended).** After the pinned Factory
  tab, one chip `✓ 10 finished ▾`; finished stage tabs are not drawn in the
  strip. Its menu lists them in run order with icon, stage (`#2` when a
  stage repeats) and time, then `Close finished tabs`.
- **B · Shorter finished tabs.** A finished stage tab shows only its icon
  and stage, dimmed, no agent name, no tick. About half as wide; long runs
  still overflow.

```
Today   Factory │ Λ ✓ Antigravity · self_review │ ✦ ✓ Claude · code_review_fixes │ Λ ✓ Antigravity · se…
A       Factory │ ✓ 10 finished ▾ │ ✦ Claude
```

### Header options

- **A · Chips and a one-line request (recommended).** Three rows: title;
  chips `omar-harness` `Request to Ready PR` `Dec 6, 4:52pm · 12h 15m`
  `Guarded` `risk medium` `proof ✓`; `Request` + the request on one line
  + `Show all`.
- **B · Request behind a button.** Two rows; a `Request` button on the
  title row opens it in a popover. The ask is no longer on screen.

### Result options

- **A · Labelled rows (recommended).** Field names in a 76 px column, values
  beside them, `summary` first, each value cut at three lines with
  `Show all`, `next` left out.

## Behavior

The recommended set: graph **B**, tabs **A**, header **A**, result **A**,
plus the attempt-line cleanup. Three pull requests (see Decisions).

### PR 1: metro graph

Applies to every run pane (a task's Factory tab and the Factories page).
The Workflows page keeps its boxes.

- **Fix stages tuck under their parent.** A stage the start reaches whose
  every route goes back to one earlier stage P (code_review_fixes → self_review,
  resolve_conflicts → sync_base, ci_fixes → monitor_ci) is drawn under P,
  not in a column of its own. Two such stages under one P stack. A column
  left empty closes up.
- **Stops.** Each main-line stage is a stop on one horizontal line, spaced
  116 px apart (stretching to at most 160 px to fill a wide pane). Above the
  stop: its name (12 px semibold) and its status line (11 px). Fix stages
  are smaller stops 68 px under their parent, name and status under them.
- **Look by state** (same tones as today's boxes):
  - done: 14 px green dot, green status;
  - running: 18 px accent dot with today's breathing glow;
  - waiting: 18 px amber dot (`Needs you`, `Needs approval`);
  - failed or stopped: 18 px red dot;
  - not reached: 14 px hollow dot, name in tx2, no status line;
  - open stage: a 2 px tx0 ring with a bg0 gap, whatever its state.
- **Status line.** `stage_status` without the leading `Done · ` for a done
  stage (`18m · 2 attempts`); every other wording as today.
- **Long labels.** A name or status line wider than the stop spacing less
  8 px is cut with an ellipsis; the stop's tooltip then starts with the
  full name and status. Tucked stops may use up to twice the spacing, as
  long as no other tucked stop is in the next column.
- **Lines.** The main line between stops is green (3 px) where the run
  went, border2 (2 px) ahead of it. A fix loop is a short down route and
  an up route side by side, with arrowheads, and a `max N` pill to their
  left (the cap with extra rounds granted, as `edge_label` counts it). Its
  tooltip: `Fix rounds: up to N`, then the route's `when` text. A feedback
  or retry self-loop is a small arc under the stop with `feedback` or
  `retry` under it. Any other route to a tucked stage (verify →
  code_review_fixes) is a curve into the side of that stop.
- **Branches.** A workflow with two forward stages in one column (after
  tucking) draws the second on its own line below the tucked stops and
  their labels (80 px under the lowest of them), joined by curves, labels
  above its stops as on the main line. Its own tucked stops hang under it
  the same way.
- **Skip routes.** Hidden unless **Show skip routes** is on, as today. When
  on, they arc below everything in stacked lanes.
- **Clicks and keys.** The stop with its name and status is one target:
  click opens the stage, double-click opens its terminal, the tooltip is
  `stage_about` as today. Role, label and selected state as today.
- **Width.** No shrinking. If the stops at 96 px spacing do not fit, the
  graph scrolls sideways at full size and is scrolled to the open stage
  as today.

### PR 2: header, result and attempt line

- **Header.** Row 1 unchanged. Row 2 is chips (`surface` fill, tx1 text,
  11.5 px, wrapping): repo; workflow; start and duration in one chip
  (`Dec 6, 4:52pm · 12h 15m`, or `· running 7h 9m`); permissions level
  (`Guarded`, tooltip `Guarded permissions`); then the verify words, `risk
  high` in amber as today and `proof ✓` in green. Row 3: `Request` (11 px
  semibold tx2), the request on one line with an ellipsis, `Show all`.
  `Show all` expands it in place (today's 240 px scroll box) and becomes
  `Show less`. A run with no request has no row 3. The workflow note
  stays under it.
- **Result.** A Done result is a grid: field names in a 76 px column (12 px,
  tx2, first letter capitalised), values beside them as Markdown. Order:
  `outcome`, `verdict`, `note`, `commit`, then `summary`, then the rest by
  name, `failures` last. `next` is left out (the attempt line shows it).
  A value taller than three lines is cut there with `Show all` (then
  `Show less`) under it. Plans' `items` and `coverage` tables keep today's
  rendering in the value column. Ask, Fail and no-result texts stay as
  today. **Copy** and the reader (**Expand**) still give everything,
  `next` included.
- **Attempt line.** `no corrections` and `no nudges` are left out when
  zero; `1 correction`, `2 nudges` still show, highlighted as today.

### PR 3: folded stage tabs

- In a task member pane, a stage tab whose attempt is finished and that
  is not the active tab is not drawn in the strip. Finished means its
  saved title carries the tick (`is_stage_tab_title` with the `✓ `
  prefix), which `retitle_factory_tabs` sets and which survives a restart
  even when the run is no longer loaded. When there is at least one, a chip
  `✓ N finished ▾` sits right after the pinned tabs.
- The chip opens a menu like the tab menu: one row per folded tab in tab
  order, with the agent icon, the stage (`self_review #2` when the run has
  more than one attempt of it) and the attempt's duration when the run is
  on the factory board (left out when it is not); a divider; then
  `Close finished tabs`.
- Picking a row activates that tab. While active it is drawn in the strip
  at its own place; once another tab is active it folds again.
- `Close finished tabs` closes every folded tab the way its × would. Tabs
  of a run still running that are not finished are never folded or
  closed.
- **Open terminal**, **Open task** and double-clicking a stop find a
  folded tab as today: it is still open, only not drawn.
- Panes with no factory tabs show no chip. The tab context menu, drag
  reordering and `+` are unchanged.

### Unchanged

The Workflows page graph, the footer controls, the review and questions
cards, run controls, the skill card, the mark-done question and the
conductor clearance.

## Approach

### PR 1

**`crates/factory/src/layout.rs`**

- New `pub fn tuck_fix_stages(l: &mut Layout)`: for each node S other than
  the start, reached from the start (`layout()` classes every route out of
  an unreachable stage as Back, so those stay in their own column), whose
  every edge out (ignoring self-loops) goes to the same
  stage P with `EdgeKind::Back`, move S to P's column, in the first free
  row below P. Then drop empty columns and renumber, and recompute
  `columns` and `rows`. Add `pub tucked: Vec<(String, String)>` (S, P)
  to `Layout`, empty from `layout()`. Unit tests on the Ready PR
  blueprint: 10 columns, the three fix stages in row 1 under their
  parents, every other stage in row 0.

**`crates/harness-app/src/workspace/ui/factory_graph.rs`**

- New pure `metro_geometry(l, taken, width, label) -> MetroGeometry`
  (`stops: Vec<Stop { stage, centre, tucked, row }>`, `edges:
  Vec<EdgePath>`, `size`), with the spacings above as constants. Reuse
  `EdgePath` (and its `label`, `when`, `midpoint`) and `paint_edges`;
  add a cap-pill origin beside a fix loop. The box geometry and its tests
  stay for the Workflows page.
- New `stop(...)` element builder next to `stage_box`, taking a
  `StopLook` (dot colour and size, ring, name colour, status line, aria).
- Tests: Ready PR at 1232 px fits at 116 px spacing with no edge crossing
  a stop or label; fix loops run between parent and tucked stop; not
  reached stops have no status; a too-narrow width scrolls (size wider
  than the width) and never shrinks.

**`ui/factory_run_render.rs`**

- `render_factory_run` applies `tuck_fix_stages` after `with_loose_stages`
  (and before `hide_untaken_skips`) and calls `metro_geometry`.
- `render_factory_graph` draws stops and pills instead of boxes and
  labels; the reveal scroll, scroll bar and skip toggle stay.
- `graph_layout`'s cache key is unchanged (tucking is deterministic).

**`CHANGELOG.md`**: an Unreleased line.

### PR 2

- `ui/factory_run_render.rs` `render_factory_header`: chips row, one-line
  request row; reuse `pane.request_expanded`.
- `workspace/factory_board.rs`: new `result_fields(bp, run, index) ->
  Option<Vec<(String, String)>>` (label, Markdown), shared with
  `result_markdown` so Copy and the reader are unchanged; `summary`
  joins `RESULT_LEAD` after `commit`. `None` for non-Done results.
- `ui/factory_record.rs`: render Done results from `result_fields` as a
  grid, one Markdown entity per field (cached like today's, keyed by
  attempt and field), clamped by line height × 3 with a per-field toggle
  kept in `RunPane` (`HashSet<(usize, String)>`).
- Attempt line: skip the corrections and nudges parts when the count is 0.
- `CHANGELOG.md`: an Unreleased line.

### PR 3

- `workspace/factory.rs`: `folded_stage_tabs(pane: &PaneSet) -> Vec<(u64,
  FoldedTab { stage, attempt_no: Option<u32>, took_secs: Option<u64> })>`:
  the tabs whose title is a ticked stage title, in tab order, enriched
  from the factory board's attempt with the same `tab_id` when it is
  there. The icon comes from the tab as the strip draws it today.
- `ui/center.rs` `render_center`: split `scrolled` into drawn and folded
  (folded unless active), render the chip after the pinned tabs, and the
  menu with the existing tab-menu components (`tab_menu_row`). Keep
  `scroll_to_item` indices on the drawn list.
- `Close finished tabs` calls the existing per-tab close.
- `CHANGELOG.md`: an Unreleased line.

## Decisions

- **Graph: B, metro line.** *Assumption.* A only tidies the routes and
  still needs about 1240 px; C hides the shape of the run behind a switch.
  Open question.
- **Fix stages tuck under their parent in both A and B.** *Assumption.*
  It removes every crossing in the screenshot. It happens in the factory
  crate so it can be tested on the real blueprint.
- **Workflows page keeps its boxes and its layout.** *Assumption.* Boxes
  there are what you click to edit; the crowding is in runs. Open question.
- **No graph scaling.** *Assumption.* The metro graph scrolls at full size
  when it cannot fit, rather than shrink text below 12 px.
- **Tabs: A, fold finished tabs, and they stay open.** *Assumption.*
  Closing them would end the agent sessions and break Open terminal. Open
  question.
- **Header: A.** *Assumption.* The request stays on screen. Open question.
- **Result: A, `next` dropped from the grid only.** *Assumption.* Copy and
  the reader keep it, so nothing is lost.
- **`risk medium` stays neutral**, `risk high` amber as today; `proof ✓`
  turns green. *Assumption.*
- **Three PRs** (graph; header, result and attempt line; tabs).
  *Assumption.* The graph touches the factory crate and the shared graph
  file, the tabs touch the shared tab strip, and both are independent of
  the header and result. Open question (with which areas are in scope).
- **Text style**: no em-dashes or Oxford commas in any new app text.

## Validation

- [ ] OO-5's run (or a Ready PR run with the same loops) in a 1280 px pane
      shows all 13 stages with no sideways scroll and no route crossing
      a stop or a label.
- [ ] code_review_fixes, resolve_conflicts and ci_fixes are drawn under
      self_review, sync_base and monitor_ci, with `max N` pills.
- [ ] A long custom stage name or `Running · 41m · 2 attempts` is cut
      with an ellipsis and shown whole in the tooltip.
- [ ] Every stage state (running, paused, waiting, approval, failed,
      stopped, done, done in the idea, not reached, open) has its look.
- [ ] A too-narrow pane scrolls the graph at full size and reveals the
      open stage.
- [ ] Click, double-click, tooltips and Show skip routes work as before.
- [ ] The Workflows page graph is unchanged.
- [ ] `tuck_fix_stages` (including an unreachable stage that is not
      tucked) and `metro_geometry` unit tests pass; existing
      `factory_graph.rs` tests still pass.
- [ ] Header is three rows with chips; Show all and Show less work; a run
      with no request has no request row.
- [ ] A Done result shows labelled rows, summary first, no `next`, long
      values cut at three lines with working Show all; Copy and the
      reader still include everything.
- [ ] The attempt line hides zero corrections and zero nudges.
- [ ] After a restart with the run no longer loaded, ticked stage tabs
      still fold.
- [ ] A finished run's member pane shows Factory, `✓ N finished ▾` and the
      task's own tabs; picking a row shows and activates that tab; it
      folds again when another is active.
- [ ] Close finished tabs closes only finished stage tabs.
- [ ] Open terminal and Open task still reach folded tabs.
- [ ] Light theme reads correctly for every changed part.
- [ ] `cargo test` and `cargo clippy` pass from `crates/harness-app` and
      for `crates/factory`; a CHANGELOG line per PR.
