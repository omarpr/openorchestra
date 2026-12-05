# Keep Approve and Feedback in reach

## Problem

When a factory stage waits for the user (approval, open questions, or
feedback), the controls to act on it are hard to get to. The requester:
"hard to get to the approve button at the bottom ... it's causing issues
when an approval/comments are required."

How the run view is laid out today (the Factory page and a task's Factory
tab share it: `factory_view.rs` `render_factory_run` ->
`factory_record.rs` `render_factory_record`):

- The run header, the skill card, the pipeline graph and its scroll bar take
  a fixed height. Only the stage record under them scrolls
  (`#factory-record`). On a normal window that is about the bottom half (see
  the requester's screenshot).
- Inside the record the order is: stage header, review card (brief items,
  coverage tables, questions with answer choices and "Other" boxes, no
  height cap), attempts card (the newest attempt opens on its Result tab in
  a panel up to 60% of the window tall, `panel_max_h`, never under 10
  lines), and last the controls card: the Feedback box, **Send feedback**,
  **Approve** / **Split into N PRs** / **Build as one PR**, **Send answers**.
  A `conductor_scroll_clearance` spacer follows it.
- So Approve and Feedback sit one or more screens down, under the review and
  the result. The bar's **Review** opens the record at the top.
- Second cause: `contain_scroll` keeps the wheel inside any inner box that
  has overflow, even once that box is scrolled to its end. The Result panel,
  value boxes and coverage tables can fill most of a short record, and the
  wheel then never reaches the record.

## Behavior

### A pinned action footer

The stage's controls move out of the scrolling record into a footer pinned
under it. The footer is always visible while the record shows; the record
scrolls above it.

```
┌ header / skill card / graph (unchanged) ───────────────────────────┐
├ record (scrolls) ──────────────────────────────────────────────────┤
│ spec · Claude Code · approval required                 2 attempts  │
│ ┌ review card (brief, coverage, questions) ┐                       │
│ ┌ attempts card ┐                                                  │
├ footer (pinned) ───────────────────────────────────────────────────┤
│ Feedback [                                                    ]    │
│            [Send feedback] [Build as one PR] [Approve / Split…]    │
└────────────────────────────────────────────────────────────────────┘
```

- The footer shows exactly when the controls card shows today: the open
  stage is the stage the run stopped at, and this instance can act on it
  (`stopped_here`, `action != RowAction::None`). Clicking another stage in
  the graph shows that stage's record without a footer, as today; clicking
  the waiting stage again brings it back.
- All four control states move to the footer, with the same buttons, labels,
  ids, tooltips and enabled rules as today:
  - **Approval / Review** (`AwaitingApproval` with `Approve` or `Review`):
    Feedback box, Send feedback, Build as one PR (plans of several items),
    Approve / Split into N PRs / Build as one PR, and Send answers while the
    answers differ from the recommendations.
  - **Question** (`NeedsYou` with `Answer`): the question, the Answer box,
    Send answer.
  - **Held**: the hold reason and the held actions.
  - **Retry**: the Retry button.
- The review card (brief items, coverage, questions and their answer
  choices) stays in the record, at the top, where it is read before acting.
  Picking answers there still updates the footer's buttons (Approve disables
  and Send answers shows) as it does today.
- The question (`NeedsYou`) and the hold reason are free text. In the
  footer each shows up to 4 lines, then scrolls inside its own box.
- The Feedback and Answer boxes are shorter than today's 3 to 8 lines: at
  least 2 lines and up to 5 lines, then the text scrolls inside the box.
  Typing a long note does not push the record off the pane.
- The footer has a top border and the view's background, so it reads as
  part of the view and not as a card inside the record.
- When no stage is open, or the open stage has nothing to act on, there is
  no footer and the record runs to the bottom as today.

### Short panes

Today the header, skill card and graph keep their full height (about 500px
in the screenshot) and only the record shrinks. With a footer that is not
enough: on a short pane the footer would be pushed past the bottom and
clipped. Height now gives way in this order:

1. The record shrinks, down to 120px.
2. Then the block above it (header, skill card, mark-done question, graph
   and its scroll bar) shrinks and scrolls vertically inside itself.
3. The footer never shrinks. Its buttons stay on screen on any pane tall
   enough to hold the footer itself (about 140px).

On a pane of normal height nothing changes above the record: the top block
only scrolls when the pane is too short to hold it, a 120px record and the
footer.

- `panel_max_h` keeps measuring the record's own box, which is now shorter
  by the footer, so panels shrink with it. No change to its rules.

### The conductor

The conductor stands at the bottom right by default (on by default,
`DEFAULT_OFFSET` 16px from the right, 36px up, 88px figure). That is where
the footer's primary button lands, and a pinned footer cannot be scrolled
out from under him.

- While he is shown, his bottom edge is within the footer's band (lower than
  160px from the window's bottom) and he stands in the right half of the
  window, the footer leaves room on its right: his distance from the
  window's right edge plus his width plus 8px (112px by default). The
  Feedback box and the buttons end left of him.
- Dragged up, off to the left half, or hidden: no room is left.
- In a task's Factory tab with the diff panel open, the tab does not reach
  the window's right edge, so he stands over the diff panel. The room is
  still left (a little wasted width, nothing covered). Accepted for
  simplicity.
- The record's end spacer (`conductor_scroll_clearance`) stays only when
  there is no footer, so a running stage's last attempt can still scroll up
  above him. With a footer the record does not end with controls, and the
  spacer is dropped.

### The wheel reaches the record

A wheel over an inner scroll box (an attempt's tab panel, a review value
box, a coverage table, the expanded request) scrolls that box while it can
move. A wheel event that the box cannot use (it is already at its top and
the wheel goes up, already at its bottom and the wheel goes down, or it has
nothing to scroll) scrolls the record instead.

- A trackpad fling that reaches the end of a panel carries on into the
  record. Accepted: the record is what the user wants to reach.
- A box that fits its content never keeps the wheel (today's rule, kept).

### Unchanged

- **Review** in the sidebar row and the task's factory bar opens the record
  of the waiting stage as today. The footer makes its controls visible
  without scrolling, so no auto-scroll is added.
- The task's factory bar keeps its one-click Approve / Review. It does not
  gain a feedback box.
- The header and graph keep their size while a stage waits, unless the
  pane is too short to hold them (see Short panes).

## Approach

All in `crates/harness-app/src/workspace/ui/`.

1. **Split the controls from the record** (`factory_record.rs`).
   - `render_factory_record` stops adding the controls card. Hoist the
     `action` / `stopped_here` test into a small method (for example
     `factory_record_controls(&self, pane, key, e, hx, cx) ->
     Option<AnyElement>`) that returns `render_factory_controls`'s element
     for the open stage, or `None`. The review card keeps using the same
     test to decide whether it shows.
   - `render_factory_controls` builds the footer contents. The question
     and the hold reason go in a box capped at 4 lines with `contain_scroll`
     and its own `pane.scroll(..)` handle.
   - Box height: the editor sets it, not the wrapper. `note_editor`
     (`factory_view.rs`, used only for this Feedback and Answer) makes
     `Editor::auto_height(3, 8, ..)`; make it `auto_height(2, 5, ..)`. The
     `task_input` wrapper's `min_h(72px)` / `max_h(160px)` would then hold
     the box taller than its text, so override them on the returned
     `Stateful<Div>` to fit 2 to 5 editor lines plus the wrapper's padding.
     Do not change `task_input` itself (the New Task dialog uses it).
2. **Pin the footer** (`factory_view.rs` `render_factory_run`).
   - After the `#factory-record` child, add the footer as a `flex_none`
     sibling: `border_t_1`, `p_3`, the view's background, the right
     padding from the conductor rule below, and the controls element.
   - Wrap the header, skill card, mark-done question, graph and graph
     scroll bar in one top block with an id, `flex_shrink` (basis auto),
     `min_h_0` and `overflow_y_scroll` with its own `ScrollHandle` on the
     pane. Give `#factory-record` `min_h(px(120.0))` in place of `min_h_0`.
     With the record's basis at 0 (`flex_1`), flex layout then shrinks the
     record first down to 120px, then the top block, never the footer.
     Check that the graph's horizontal scroll, `graph_reveal` and the
     header's own scroll boxes still behave inside the new block.
   - Add the `conductor_scroll_clearance` spacer inside the record only when
     there is no footer.
3. **Conductor room** (`conductor.rs`).
   - Add a pure `footer_clearance(shown: bool, offset: [f32; 2], window_w:
     f32) -> f32` next to `scroll_clearance`: 0 unless shown, `offset[1] <
     FOOTER_BAND` (160.0) and his left edge (`window_w - offset[0] -
     FIGURE`) is right of `window_w / 2`; otherwise `offset[0] + FIGURE +
     8.0`. Expose it through a `conductor_footer_clearance(&self, window)`
     method like `conductor_scroll_clearance`.
4. **Wheel chaining** (`factory_record.rs` `contain_scroll`, `keeps_wheel`).
   - How gpui scrolls (`gpui/src/elements/div.rs`, the `ScrollWheelEvent`
     handler of a scroll box): in the bubble phase it adds the wheel's pixel
     delta (`event.delta.pixel_delta(window.line_height())`) to the offset,
     unclamped, and the next layout clamps it. That runs before the box's
     `on_scroll` listeners. So in the listener the offset already includes
     this event's delta and may sit past the end; comparing it with an
     earlier offset always says "moved". Read the position before the
     event as `handle.offset().y - delta_y` instead. No state has to be
     kept between frames, which matters because `contain_scroll` runs in
     render code and its listener is rebuilt every frame.
   - Change `keeps_wheel` to a pure `keeps_wheel(before_y: f32, delta_y:
     f32, max_offset_y: f32) -> bool`: true when the box can move the
     wheel's way from `before_y`. gpui offsets run from 0 (top) to
     `-max_offset_y` (bottom), and a positive `delta_y` scrolls toward the
     top; confirm both signs against gpui before relying on them. A box
     with `max_offset_y <= 0` never keeps the wheel, as today. Treat a
     difference under half a pixel as no room. Replace the test
     `only_a_box_with_more_to_show_keeps_the_wheel` with cases for top,
     middle and bottom in both directions, and a box that fits.
   - Every user of `contain_scroll` (tab panels, value boxes, coverage
     tables, the new footer text box) gets the new behavior.

## Decisions

- **Pinned footer over reordering or auto-scroll.** Moving the controls
  above the attempts card still leaves them under a long review; scrolling
  to them on Review hides the review the user must read first. A footer
  keeps both. *Assumption: the requester left the approach open.*
- **All four control states move together** (Approve/Review, Answer, Held,
  Retry), so the controls always live in one place. *Assumption.*
- **The footer follows today's rule** and shows only on the waiting stage's
  record. *Assumption; listed in open questions.*
- **Review card stays in the record.** Only the act-on-it controls are
  pinned. *Assumption.*
- **Footer boxes are 2 to 5 lines; question and hold reason up to 4 lines.**
  *Assumption.*
- **Conductor: the footer leaves room on its right when he stands at the
  bottom right**, rather than moving him or left-aligning the buttons.
  *Assumption.*
- **Wheel chaining is in scope**, because the footer makes the record
  shorter and the questions that gate Send answers sit under value boxes
  and coverage tables. *Assumption.*
- **Short panes: the record yields down to 120px, then the top block
  scrolls, the footer never shrinks.** *Assumption.*
- **No change to the factory bar or the Review entry points**, and the
  header and graph keep their size whenever the pane can hold them.
  *Assumption.*

## Validation

- [ ] On the Factory page and in a task's Factory tab, a stage waiting for
      approval shows Feedback, Send feedback and Approve pinned at the
      bottom without scrolling, with the review card and a long Result
      panel open above.
- [ ] A plan of several items shows Send feedback, Build as one PR and Split
      into N PRs in the footer; a one-item plan shows Build as one PR as the
      primary button, as today.
- [ ] Picking a non-recommended answer in the review card disables Approve
      in the footer and shows Send answers; Send answers sends them.
- [ ] Send feedback with a note runs the stage again, as today.
- [ ] A `NeedsYou` question shows the question, the Answer box and Send
      answer in the footer; a question longer than 4 lines scrolls inside its
      box.
- [ ] A held run shows its reason and held actions in the footer; a stalled
      or failed run shows Retry there.
- [ ] Opening another stage's record hides the footer; opening the waiting
      stage again shows it. A running stage shows no footer.
- [ ] A long note in the Feedback box grows it to 5 lines, then it scrolls;
      the footer does not grow further.
- [ ] On a short pane (window about 600px tall, or the task tab in a split
      with the request expanded) the footer's buttons stay fully visible,
      the record keeps at least 120px while the top block can still give
      way, and the top block scrolls to show its hidden part. On a tall
      window the header and graph look as they do today.
- [ ] With the conductor at his default spot, no footer button or box is
      under him. Dragged to the upper half or the left half, the footer uses
      its full width. With him hidden, no room is left.
- [ ] Without a footer, the record still ends with the conductor spacer so a
      running stage's last attempt scrolls up above him.
- [ ] Scrolling the wheel over a Result panel, a review value box or a
      coverage table scrolls it to its end, and the next wheel movement
      scrolls the record. A box that fits never keeps the wheel.
- [ ] Unit tests cover `footer_clearance` (shown/hidden, default spot,
      dragged up, dragged left) and the new `keeps_wheel`; existing
      `panel_max_h` tests still pass.
- [ ] Built and tested from `crates/harness-app` (the root workspace build
      skips it). No `cargo fmt` run on the crate. Clippy clean for the
      changed files.
- [ ] Checked visually in an isolated scratch build of the app (scratch HOME
      and tmux dir), not the user's running Dev app.
- [ ] A `CHANGELOG.md` Unreleased line for the change. App text has no
      em-dashes or Oxford commas.
