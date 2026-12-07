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
   with a tick, so a long run fills the strip. The strip just scrolls
   sideways (`ui/center.rs`); only Factory is pinned.
2. **Run header** (`render_factory_header` in `ui/factory_run_render.rs`).
   Five rows: title, a dot-separated meta line, `REQUEST`, two lines of
   request, `Show full request`. About 130 px before the graph starts.
3. **Pipeline graph** (`ui/factory_graph.rs`, drawn by
   `render_factory_graph`). 10 columns of 150 px boxes with 50 px gaps need
   1970 px. Narrower panes shrink it to the 0.8 floor (names at 10.4 px,
   `Done · 18m · 2 attempts` truncated), then it scrolls sideways. Fix
   stages sit in the main grid, so their routes back run round the outside
   in lanes and cross. Labels like `fixes · max 2` sit on the lines.
4. **Stage result** (`ui/factory_record.rs`, `result_markdown` in
   `workspace/factory_board.rs`). One block of bold-keyed prose; `next`
   repeats the attempt line, which always says `no corrections · no nudges`.

The requester picked graph **A · Tidy boxes**, tabs **A**, header **A**,
kept the Workflows page as it is and asked for three PRs. On review they
added two things:

- "I prefer the stage rail as a secondary view to get more space into the
  right side." The stage rail (the old option C) becomes a second way to
  show the pipeline, a **List** view, beside the default **Graph** view.
- "When you are typing responses, you can't click enter or shift enter.
  Fix that." In the Factory view's Answer and Feedback boxes, Enter and
  Shift+Enter do nothing. Cause: `note_editor` (`ui/factory_view.rs`) makes
  an auto-height `Editor`, and Enter's `Newline` binding is scoped to
  `Editor && mode == full` (`shortcuts.rs`), so Enter falls through to the
  root's `menu::Confirm`, which nothing in the Factory view handles, and
  Shift+Enter has no binding at all.

## Mocks

Final mocks (dark theme, the app's colours, the OO-5 run) are on a private
design canvas; its link is in this stage's result, not here. Artboards:
**Today** (before), **Final · graph view**, **Final · list view**, **Final ·
graph and list states** and **Final · tabs, header, result and reply
boxes**. The
text below is the reference; the canvas shows the look.

```
Graph view, OO-5 finished, ci_fixes open (1280 px pane, nothing scrolls)

            feedback      feedback
 ┌triage┐ ┌spec──┐  ┌plan──┐  ┌implement┐ ┌self_review┐×2 ┌verify─┐ ┌sync_base┐×2 ┌create_pr┐ ┌monitor_ci┐×2 ┌handoff──┐
 │1m    │→│15m   │→ │5m    │→ │2h 15m   │→│8m         │→ │8h 12m │→│1s       │→ │27s      │→│18m       │→ │Needs you│
 └──────┘ └──────┘  └──────┘  └─────────┘ └───────────┘  └───────┘ └─────────┘  └─────────┘ └──────────┘  └─────────┘
                                             ↓ ↑ max 2  ╭─╯           ↓ ↑ max 2               ↓ ↑ max 3
                                          ┌code_review_fixes┐      ┌resolve_conflicts┐     ┏ci_fixes━━━┓
                                          │4m               │      │3m               │     ┃5m         ┃
                                          └─────────────────┘      └─────────────────┘     ┗━━━━━━━━━━━┛

List view: the pipeline is a rail on the left, the record gets the rest

 PIPELINE · 13 OF 13   [Graph|List] │ ci_fixes · Claude Code                       1 attempt
 ✓ triage                       1m  │ Fixes the checks that failed on the pull request…
 ✓ spec                        15m  │ ▾ #1 4:44am → 4:49am · 5m   done → monitor_ci
 …                                  │   Prompt  Inputs  Result
 ✓ self_review            ×2    8m  │   Summary  Two failures. cargo-audit (both runs)…
   ↻ ✓ code_review_fixes        4m  │   Checks   cargo audit --file Cargo.lock in the…
 …                                  │
 ● handoff               Needs you  │
```

## Behavior

Three pull requests (the requester's choice). The Workflows page keeps its
boxes and layout throughout.

### PR 1: tidy graph and the List view

Applies to every run pane (a task's Factory tab and the Factories page).

**Graph view (the default)**

- **Fix stages tuck under their parent.** A stage the start reaches whose
  every route (self-loops aside) goes back to one earlier stage P
  (code_review_fixes → self_review, resolve_conflicts → sync_base,
  ci_fixes → monitor_ci) is drawn in P's column on the row below it, not in
  a column of its own. Two such stages under one P stack. A column left
  empty closes up.
- **Boxes.** 108 × 40 px with 16 px between columns (10 columns: 1224 px)
  and 40 px between rows. The gap stretches to fill a wider pane, up to
  48 px, as today. Name 12 px semibold, status line 11 px, both cut with an
  ellipsis; the stage icon as today. Fill, border and colour by state as
  today's boxes; the open stage keeps today's ring. A box on a row below
  the main row (a tucked or branch stage) widens to fit its name, up to
  232 px, when the cell to its right on that row is empty
  (`code_review_fixes` and `resolve_conflicts` in OO-5 are 140 px).
- **Status line.** A done stage shows its time only (`8m`, `2h 15m`), not
  `Done · `; green says done. Other states keep today's words without the
  attempts part: `Running · 41m`, `Needs you`, `Needs approval`,
  `Failed`, `Stopped`. A stage not reached has no status line and a dim
  name.
- **Repeats.** A stage with more than one attempt gets a `×N` badge on its
  top right corner (16 px high, tx1 on surface, border in the stage's
  colour), tooltip `N attempts`.
- **Tooltip.** `stage_about` as today, now starting with the full name and
  status line when either is cut.
- **Routes.** Forward routes as today. A fix loop is a short down route
  from the parent's bottom to the tucked box and an up route beside it,
  with a `max N` pill (the cap with extra rounds granted, as `edge_label`
  counts it) to their right; tooltip `Fix rounds: up to N`, then the
  route's `when` text. A feedback or retry self-loop is today's small arc
  above the box with `feedback` or `retry` beside it, not on the line. Any
  other route into a tucked stage (verify → code_review_fixes) curves into
  that box's right side. Any other back route (between two stages on the
  main row, as a custom workflow may have) keeps today's lanes above or
  below the boxes, with its label on the lane beside its start, not on
  the line. No label sits on a line.
- **Branches.** A second forward stage in one column (after tucking) is
  drawn on its own row below every tucked stage: tucked stages always take
  the rows right under the main row, branch rows come after them, so a
  fix loop never crosses a branch box.
- **Skip routes.** Hidden unless **Show skip routes** is on, as today.
- **Width.** No shrinking: the graph is always drawn at full size. If it
  does not fit at 16 px gaps it scrolls sideways (scroll bar and reveal of
  the open stage as today).
- **Clicks and keys.** Click opens a stage, double-click opens its
  terminal, as today. Roles, labels and selected state as today.

**The Graph | List switch**

- A two-segment switch `Graph` `List` at the right end of the PIPELINE
  heading, after **Show skip routes**. Tooltip on List: `Show the stages as
  a list beside the record`.
- The choice is app-wide and kept across restarts. Graph is the default.

**List view**

- The header (all three rows) and the skill card and mark-done question
  stay above, as in Graph view.
- Under them the pane splits: a 264 px rail on the left (bg1, a border on
  its right), the stage record on the right with its own scroll and the
  footer (answer, feedback and run controls) under it in the right column.
- The rail's top row: today's `pipeline_label` (`PIPELINE · 4 OF 5`
  style) and the switch with List on.
  **Show skip routes** is not shown in List view. Then one 32 px row per
  stage, in layout order: main stages by column, each tucked stage right
  under its parent, indented 24 px with a `↻` before it. A branch row
  stage comes after the column it sits in, not indented.
- A row: a 14 px state dot in the colour the stage's `BoxLook` gives its
  box, so every state a box has (paused and approval included) has a row
  look: green with a tick when done, accent with today's breathing glow
  when running, amber when waiting, red when failed or stopped, hollow
  when not reached. Then the name (12.5 px, cut with an
  ellipsis), the `×N` badge, and on the right the status line (tx2 when
  done, the state's colour otherwise). Waiting rows have an amber wash.
  The open stage's row has the surface fill and a 2 px tx0 bar on its
  left. Not reached rows have a dim name and no status.
- The rail scrolls when the stages do not fit and is scrolled to the open
  stage when a run is chosen.
- Click, double-click and tooltip as on a box. Rows are buttons with the
  stage as their label and `selected` on the open one; ↑ and ↓ move
  between rows when one has focus.
- **Narrow panes.** Below 640 px of pane width List view cannot fit: the
  Graph view is drawn and the List segment is disabled, tooltip `Needs a
  wider pane`. The saved choice is kept for when the pane widens.

### PR 2: header, result, attempt line and reply boxes

- **Header.** Row 1 unchanged. Row 2 is chips (`surface` fill, tx1 text,
  11.5 px, wrapping): repo; workflow; start and duration in one chip
  (`Dec 6, 4:52pm · 12h 15m`, or `· running 7h 9m`); permissions level
  (`Guarded`, tooltip `Guarded permissions`); then the verify words, `risk
  high` in amber as today and `proof ✓` in green. Row 3: `Request` (11 px
  semibold tx2), the request on one line with an ellipsis, `Show all`.
  `Show all` expands it in place (today's 240 px scroll box) and becomes
  `Show less`. A run with no request has no row 3. The workflow note stays
  under it.
- **Result.** A Done result is a grid: field names in a 76 px column
  (12 px, tx2, first letter capitalised), values beside them as Markdown.
  Order: `outcome`, `verdict`, `note`, `commit`, then `summary`, then the
  rest by name, `failures` last. `next` is left out (the attempt line shows
  it). A value taller than three lines is cut there with `Show all` (then
  `Show less`) under it. Plans' `items` and `coverage` tables keep today's
  rendering in the value column. Ask, Fail and no-result texts stay as
  today. **Copy** and the reader (**Expand**) still give everything, `next`
  included.
- **Attempt line.** `no corrections` and `no nudges` are left out when
  zero; `1 correction`, `2 nudges` still show, highlighted as today.
- **Enter and Shift+Enter in the reply boxes.**
  - **Answer** box (a stage that needs you): Enter does what **Send
    answer** does; Shift+Enter starts a new line.
  - **Feedback** box (a stage awaiting approval): Enter does what **Send
    feedback** does (with open questions that sends the answers with the
    note, as the button does today); Shift+Enter starts a new line. Enter
    never approves.
  - An open question's single-line **Other…** box: Enter does what **Send
    answers** does when that button is shown and enabled; otherwise
    nothing.
  - When the button Enter stands for is disabled (blank box), Enter does
    nothing and the box keeps its text.
  - Enter while an input method is composing finishes the composition and
    does not send.
  - Under the Answer and Feedback boxes, left of the buttons: `Enter sends
    · Shift+Enter for a new line` (12 px, tx2), as in the Workflows chat.

### PR 3: folded stage tabs

- In a task member pane, a stage tab whose attempt is finished and that is
  not the active tab is not drawn in the strip. Finished means its saved
  title carries the tick (`is_stage_tab_title` with the `✓ ` prefix),
  which `retitle_factory_tabs` sets and which survives a restart even when
  the run is no longer loaded. When there is at least one, a chip
  `✓ N finished ▾` sits right after the pinned tabs; N counts the tabs
  folded now, so it drops by one while a picked tab is shown.
- The chip opens a menu like the tab menu: one row per folded tab in tab
  order, with the agent icon, the stage (`self_review #2` when the run has
  more than one attempt of it) and the attempt's duration when the run is
  on the factory board (left out when it is not); a divider; then `Close
  finished tabs`.
- Picking a row activates that tab. While active it is drawn in the strip
  at its own place; once another tab is active it folds again.
- `Close finished tabs` closes every folded tab the way its × would. Tabs
  of a run still running that are not finished are never folded or closed.
- **Open terminal**, **Open task** and double-clicking a stage find a
  folded tab as today: it is still open, only not drawn.
- Panes with no factory tabs show no chip. The tab context menu, drag
  reordering and `+` are unchanged.

### Unchanged

The Workflows page graph, the footer's buttons, the review and questions
cards, run controls, the skill card, the mark-done question and the
conductor clearance.

## Approach

### PR 1

**`crates/factory/src/layout.rs`**

- New `pub fn tuck_fix_stages(l: &mut Layout)`: for each node S other than
  the start, reached from the start (`layout()` classes every route out of
  an unreachable stage as Back, so those stay in their own column), whose
  every edge out (ignoring self-loops) goes to the same stage P with
  `EdgeKind::Back`, move S to P's column, in the first free row below P.
  Then drop empty columns, renumber, and recompute `columns` and `rows`.
  Add `pub tucked: Vec<(String, String)>` (S, P) to `Layout`, empty from
  `layout()`. Tucked stages take the rows right under row 0; any branch
  stage already in those rows moves down below them. Unit tests on the
  Ready PR blueprint: 10 columns, the three fix stages in row 1 under
  their parents, every other stage in row 0; an unreachable stage is not
  tucked; a column holding a branch stage and a fix stage puts the fix
  stage in row 1 and the branch in row 2.

**`crates/harness-app/src/workspace/ui/factory_graph.rs`**

- A per-caller `GraphStyle { box_w, box_h, col_gap, max_gap_stretch,
  row_gap, min_scale }` with `GraphStyle::RUN` (108, 40, 16, 3.0, 40, 1.0)
  and `GraphStyle::WORKFLOW` (today's constants: 150, 46, 50, 3.0, 30, the
  caller's floor). `graph_geometry` and `graph_geometry_floored` take it;
  `workflows_view.rs` passes `WORKFLOW`, so its output is unchanged.
- Fix loops: for an edge pair between a tucked stage and its parent, route
  straight down and up between the boxes (no lanes) and give `EdgePath` a
  pill origin to their right. Self-loop labels move beside the arc. A
  route into a tucked stage from elsewhere ends at its right side.
- `stage_box` gains an optional `×N` badge and an optional status line
  (`None` for not reached), with name and status cut with an ellipsis.
- Tests: Ready PR at 1260 px (a 1280 px pane) fits at scale 1.0 with no
  edge crossing a box or a label; a narrower width keeps scale 1.0 and is
  wider than the width; every existing Workflows geometry test passes unchanged.

**`ui/factory_run_render.rs`**

- `render_factory_run` applies `tuck_fix_stages` after `with_loose_stages`
  (before `hide_untaken_skips`) and calls `graph_geometry` with `RUN`.
- Status text: `stage_status` without a leading `Done · ` and without the
  attempts part, which becomes the badge.
- The switch in the PIPELINE heading; in List view, `render_factory_run`
  lays out header, then a row of `render_stage_rail` and a column of
  record and footer. Below 640 px of `factory_graph_width` it draws Graph
  view.
- New `render_stage_rail(pane, key, e, bp, &l, hx, cx)`: rows from the
  tucked layout (`l.tucked` for indent), the same click handlers and
  `stage_about` tooltips as the boxes, its own `ScrollHandle` in `RunPane`
  revealed on choosing a run.

**`workspace/prefs.rs`**: `factory_stage_view: StageView { Graph, List }`,
`#[serde(default)]` Graph, saved when the switch changes.

**`CHANGELOG.md`**: an Unreleased line.

### PR 2

- `ui/factory_run_render.rs` `render_factory_header`: chips row, one-line
  request row; reuse `pane.request_expanded`.
- `workspace/factory_board.rs`: new `result_fields(bp, run, index) ->
  Option<Vec<(String, String)>>` (label, Markdown), shared with
  `result_markdown` so Copy and the reader are unchanged; `summary` joins
  `RESULT_LEAD` after `commit`. `None` for non-Done results.
- `ui/factory_record.rs`: render Done results from `result_fields` as a
  grid, one Markdown entity per field (cached like today's, keyed by
  attempt and field), clamped by line height × 3 with a per-field toggle
  kept in `RunPane` (`HashSet<(usize, String)>`).
- Attempt line: skip the corrections and nudges parts when the count is 0.
- Reply boxes, in `render_factory_footer`'s `box_for` and
  `render_factory_questions`' Other… box: the pattern in
  `ui/workflows_chat.rs` (the message box, around line 1106):
  `.on_action(menu::Confirm)` on the `task_input` wrapper calling the
  same method as the box's button (`factory_send_from_view` with `answer`
  true or false; `factory_send_answers_from_view` for Other… when its
  button is enabled), and an `on_key_down` that turns a plain Shift+Enter
  into `Newline` on the box's editor and stops it. The hint row joins the
  buttons row.
- `CHANGELOG.md`: an Unreleased line.

### PR 3

- `workspace/factory.rs`: `folded_stage_tabs(pane: &PaneSet) -> Vec<(u64,
  FoldedTab { stage, attempt_no: Option<u32>, took_secs: Option<u64> })>`:
  the tabs whose title is a ticked stage title, in tab order, enriched from
  the factory board's attempt with the same `tab_id` when it is there. The
  icon comes from the tab as the strip draws it today.
- `ui/center.rs` `render_center`: split `scrolled` into drawn and folded
  (folded unless active), render the chip after the pinned tabs, and the
  menu with the existing tab-menu components (`tab_menu_row`). Keep
  `scroll_to_item` indices on the drawn list.
- `Close finished tabs` calls the existing per-tab close.
- `CHANGELOG.md`: an Unreleased line.

## Decisions

Requester's choices:

- **Graph: A, tidy boxes**, with fix stages tucked under their parent.
- **The Workflows page keeps its boxes and layout.**
- **Tabs: A**, fold finished stage tabs into one chip.
- **Header: A**, chips and a one-line request.
- **All four areas, as three PRs**: graph; header, result and attempt
  line; tabs.
- **The stage rail is a secondary view** beside the graph.
- **Fix Enter and Shift+Enter** in the reply boxes.

Assumptions:

- **The rail is a List view behind a `Graph | List` switch**; Graph stays
  the default. The record takes the right side in List view.
- **The view choice is app-wide and kept across restarts** (in `Prefs`),
  not per run.
- **List view rides in PR 1** with the graph: it shares the tucked layout
  and the stage looks.
- **Below 640 px of pane width List view falls back to Graph.**
- **Graph never shrinks; it scrolls at full size** when it does not fit.
- **Attempt counts move to a `×N` badge** in both views; the status line
  drops `Done ·` and the attempts part.
- **Enter sends, Shift+Enter starts a new line**, as in the Workflows
  chat. Enter in Feedback sends feedback, never approves.
- **The Enter fix rides in PR 2**, which already changes the record and
  its footer.
- **Result: `next` dropped from the grid only.** Copy and the reader keep
  it.
- **`risk medium` stays neutral**, `risk high` amber as today; `proof ✓`
  turns green.
- **Folded tabs stay open**, so Open terminal and the sessions keep working.
- **Text style**: no em-dashes or Oxford commas in any new app text.

## Validation

PR 1:

- [ ] OO-5's run (or a Ready PR run with the same loops) in a 1280 px pane
      shows all 13 stages at full size with no sideways scroll and no route
      crossing a box or a label.
- [ ] code_review_fixes, resolve_conflicts and ci_fixes sit under
      self_review, sync_base and monitor_ci, with `max N` pills beside
      their loops.
- [ ] Done boxes show only their time; stages run more than once show
      `×N`; a long name or `Running · 41m` is cut with an ellipsis and
      shown whole in the tooltip.
- [ ] Every stage state (running, paused, waiting, approval, failed,
      stopped, done, not reached, open) has its look in both views.
- [ ] A too-narrow pane scrolls the graph at full size and reveals the open
      stage.
- [ ] Click, double-click, tooltips and Show skip routes work as before.
- [ ] The Workflows page graph is unchanged, and its geometry tests pass
      unchanged.
- [ ] The switch shows List view: header above, rail on the left with
      tucked stages indented, the record and footer on the right; Show
      skip routes is hidden.
- [ ] In List view, click, double-click, tooltips and ↑/↓ work on rows; the
      rail is scrolled to the open stage.
- [ ] The choice survives a restart and applies to every run pane; a pane
      under 640 px shows Graph with List disabled.
- [ ] `tuck_fix_stages` (including an unreachable stage that is not
      tucked) and geometry unit tests pass.

PR 2:

- [ ] Header is three rows with chips; Show all and Show less work; a run
      with no request has no request row.
- [ ] A Done result shows labelled rows, summary right after any lead
      fields (`outcome`, `verdict`, `note`, `commit`), no `next`, long
      values cut at three lines with working Show all; Copy and the reader
      still include everything.
- [ ] The attempt line hides zero corrections and zero nudges.
- [ ] In the Answer box Enter sends the answer and Shift+Enter adds a new
      line; the same in the Feedback box with Send feedback; Enter in a
      blank box does nothing.
- [ ] Enter in an Other… box sends the answers only when Send answers is
      enabled.
- [ ] Enter never approves; Enter during input method composition does
      not send.
- [ ] The hint `Enter sends · Shift+Enter for a new line` shows under both
      boxes.

PR 3:

- [ ] After a restart with the run no longer loaded, ticked stage tabs
      still fold.
- [ ] A finished run's member pane shows Factory, `✓ N finished ▾` and the
      task's own tabs; picking a row shows and activates that tab; it folds
      again when another is active.
- [ ] Close finished tabs closes only finished stage tabs.
- [ ] Open terminal and Open task still reach folded tabs.

All:

- [ ] Light theme reads correctly for every changed part.
- [ ] `cargo test` and `cargo clippy` pass from `crates/harness-app` and
      for `crates/factory`; a CHANGELOG line per PR.
