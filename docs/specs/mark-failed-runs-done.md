# Mark failed factory runs done from the list

## Problem

The requester: "Failed factories should be able to be right clicked and
marked as done." The attached screenshot shows the Factory page's
**Failed (2)** group with two rows, `group-tasks` and `OO-8`. Both say
`omar-harness · archived · monitor_ci failed: the PR has merge conflicts…`.

Today **Mark as done** exists (`Workspace::factory_mark_done`,
`crates/harness-app/src/workspace/factory.rs`; `Run::mark_done`,
`crates/factory/src/run.rs`). The only way to reach it is the run header's
**⋯** menu (`render_factory_run_controls` in `ui/factory_view.rs`), which
asks `MARK_DONE_QUESTION` first. That menu is shown only for a task's newest
run, on a task that is not archived, driven by this instance. The list rows
(`render_factory_row`, `render_factory_item_row` in `ui/factory_list.rs`)
have no right-click menu.

So the runs in the screenshot can never leave **Failed**. They belong to
archived tasks, an archived task's runs offer no action by design, and the
header menu is hidden for them. The requester wants these dead runs moved
out of Failed, into Done, from the list.

## Behavior

### The row menu

- Right-clicking a run's row in the Factory page list opens a small menu at
  the pointer with one item: **Mark as done**.
- The menu is offered on **Failed** rows: a row whose run's state is
  `RunState::Failed`. That includes runs stopped by you, and the rows listed
  below. Rows in other groups (running, needs you, limited, queued, done)
  get no menu. A right-click there does nothing, as today.
- Right-clicking does not choose the row and does not change the selection.
- Clicking **Mark as done** closes the menu and marks the run done at once.
  There is no confirm (see Decisions).
- A left click anywhere outside the menu closes it and does nothing else.
  The menu also closes when its run leaves the board or is no longer Failed
  (another instance retried it, or the board reloaded).

### Which Failed rows, and what each does

| Row | Menu | What Mark as done does |
| --- | --- | --- |
| Newest run of a live (not archived) task, driven here | Mark as done | The existing `factory_mark_done`: closes its attempt's tab if open, aborts a rebase it left, marks it done, continues its chain if it is an item, drains the queue |
| A run on an **archived** task (the screenshot) | Mark as done | Marks the run done on disk only (the history path below) |
| A run "replaced by a later run" on a live task (not newest, not an item) | Mark as done | The history path: its worktree belongs to the later run, so no tab is closed and no rebase is aborted |
| An **item** of a split idea on a live task, Failed (its chain was stopped) | Mark as done, enabled only when `chain_allows_mark_done` allows it, else disabled with tooltip `ITEM_MARK_DONE_NOTE` | The existing `factory_mark_done` (which also marks the stopped idea done after its last item) |
| An item of a split idea on an archived task | No menu | Nothing |
| A **split idea's** row (an idea with items, Failed when its chain was stopped) | No menu | Nothing. Its items carry the work, as `mark_done_offered` already says |
| A run another openOrchestra instance drives (`factory_run_elsewhere`) | Mark as done, **disabled**, tooltip `Another openOrchestra instance is running it` | Nothing |

### After marking

- The run is `Completed` with `marked_done_at` set, as `Run::mark_done`
  leaves it. Its attempt's existing `Fail` result and finish time are kept.
- The row moves from **Failed** to **Done**. Its line reads as any marked
  done run's does (`list_row_line` in `factory_board.rs`):
  `PR #N <state>` when the run recorded a PR (the screenshot's runs failed at
  `monitor_ci`, so they did), else `marked done by you`. The `archived ·`
  label stays on an archived task's row.
- The record's header pill reads `Done · marked by you` (`MARKED_DONE_PILL`),
  as today.
- Marking done is final. A completed run offers no Retry, as today.
- If the run is no longer Failed when the click lands (it was retried
  elsewhere in the meantime), nothing happens.
- If the history path cannot take the run's lease, nothing changes and the
  error note reads `‘<task>’: another openOrchestra instance is running this
  run.` (the note `factory_load_run` already uses). If saving fails, it is
  logged and the board reloads as it was.

### Unchanged

- The run header's **⋯** menu, its **Mark as done** and its confirm keep
  their current rules. An archived task's run header still offers no action.
- The task's Factory tab run picker gets no menu.
- No new action besides Mark as done is added to the row menu.

## Approach

### Deciding what a row offers (pure, unit tested)

Add a pure function in `crates/harness-app/src/workspace/factory_board.rs`,
next to `row_action`:

```rust
pub(crate) enum RowMarkDone {
    /// No menu on this row.
    None,
    /// Offered and enabled; act through `factory_mark_done`.
    Live,
    /// Offered and enabled; act through the history path.
    History,
    /// Offered but disabled, with this tooltip.
    Refused(&'static str),
}

pub(crate) fn row_mark_done(
    run: &Run,
    items: usize,          // the idea's items when this row is a split idea
    item_in_turn: bool,    // chain_allows_mark_done, for an item
    newest: bool,
    archived: bool,
    elsewhere: bool,       // factory_run_elsewhere
) -> RowMarkDone
```

Rules, in order:

1. Not `RunState::Failed`, or `items > 0` (a split idea): `None`.
2. An item (`run.parent.is_some()`) on an archived task: `None`.
3. `elsewhere`: `Refused("Another openOrchestra instance is running it")`.
4. `archived`: `History`.
5. An item: `Live` when `item_in_turn`, else `Refused(ITEM_MARK_DONE_NOTE)`.
6. `newest`: `Live`.
7. Otherwise (replaced by a later run): `History`.

`ITEM_MARK_DONE_NOTE` lives in `factory.rs`. Move it to `factory_board.rs`,
or import it, whichever the build allows without a cycle.

A thin `HarnessWorkspace::factory_row_mark_done(&self, e: &BoardEntry)`
wrapper in `ui/factory_view.rs` (beside `factory_row_action`) fills in the
arguments: `idea_items(&self.factory_board, e).len()`, the chain check
(`chain_allows_mark_done` over the board's runs of that idea), `e.newest`,
`e.archived` and `self.factory_run_elsewhere(&e.run.id)`.

### The history path

Add `HarnessWorkspace::factory_mark_done_history(&mut self, run_id: &str,
cx)` in `factory.rs`, next to `factory_mark_done`. It marks a run that is
history (archived task, or replaced) done without touching tabs, the
worktree, the chain or the queue:

1. Find the board entry for `run_id` and from it the task slug and name. Do
   nothing unless it is still `Failed` and `row_mark_done` still returns
   `History`.
2. If this instance has the run loaded and holds its lease
   (`self.factory.runs.get(run_id).filter(|l| l.held())`): call
   `mark_done_run` on `live.run` with its blueprint and the runs dir, then
   `save_factory_run`. No tab close, no `factory_abort_left_rebase`, no
   `factory_chain_finished`, no `factory_drain_queue`.
3. Otherwise: `lease_run(&runs_dir, run_id)` (the `factory.rs` wrapper,
   serialized with the board load's lease probes). `Ok(None)` sets the
   "another instance" note above and returns; `Err` is logged and returns.
   Read the run from `::factory::load_runs(&runs_dir)`, check it is still
   Failed, call `mark_done_run` (the board entry's blueprint, or the current
   workflow of that name, as `factory_entry_blueprint` picks it), save it
   with `::factory::save_run`, then let the lease drop. The run is never
   adopted into `self.factory.runs`.
4. `self.factory_load.drop_archived(&mut self.factory_archived, &slug)` so
   an archived task's cached entries are read again, then
   `self.reload_factory_board(cx)` and `cx.notify()`.

The archived task's worktree directory is gone (`Manager::archive` removes
it), which is why this path must not run anything in the worktree.

### The menu

- State on `HarnessWorkspace` (`workspace.rs`, near `tab_context_menu`):
  `factory_row_menu: Option<FactoryRowMenu>` with
  `struct FactoryRowMenu { run_id: String, x: Pixels, y: Pixels }`.
  Initialise it to `None` in `construct.rs`.
- `ui/factory_list.rs`: on `render_factory_row` and
  `render_factory_item_row`, when `factory_row_mark_done(e)` is not `None`,
  add `.on_mouse_down(MouseButton::Right, …)` that calls
  `cx.stop_propagation()`, sets `factory_row_menu` from the event position
  and notifies, as the sidebar task rows do (`ui/sidebar.rs`, `CardMenu`).
- `render.rs`: when `factory_row_menu` is set, draw an occluding backdrop
  that clears it on left mouse-down, then the menu, as `self.menu` and
  `tab_context_menu` are drawn. Before drawing, drop a stale menu: its run
  is not on the board, or `factory_row_mark_done` now returns `None`
  (same pattern as `render.rs`'s `tab_context_menu` check).
- The menu renderer (`render_factory_row_menu` in `ui/factory_list.rs`)
  copies `render_tab_context_menu`'s container: absolute at `x`/`y`,
  `surface2` background, `border2` border, left mouse-down swallowed. One
  item, id `factory-row-menu-mark-done`, label `Mark as done`. When
  `Refused(why)`: drawn at reduced opacity, no click, tooltip `why`. When
  enabled, the click clears `factory_row_menu`, then calls
  `factory_mark_done(&run_id, window, cx)` for `Live` or
  `factory_mark_done_history(&run_id, cx)` for `History`.

### Comments to update

These say an archived task's runs offer no action. Reword them to say the
only action an archived task's failed run offers is Mark as done from its
row's menu:

- `ui/factory_list.rs`, the `e.archived.then(…)` comment in
  `render_factory_row` ("An archived task's run is history…offers no
  action").
- `factory_board.rs`, the `archived` field of `BoardEntry`.
- `factory_board.rs`, the doc comment on `row_action`.
- `factory_board.rs`, `ArchivedCache`'s doc ("The app never loads or moves
  on an archived task's runs"): it now writes one run on Mark as done and
  drops the cache entry.

### Files

- `crates/harness-app/src/workspace/factory_board.rs`: `RowMarkDone`,
  `row_mark_done`, tests, comments.
- `crates/harness-app/src/workspace/factory.rs`:
  `factory_mark_done_history`.
- `crates/harness-app/src/workspace/ui/factory_view.rs`:
  `factory_row_mark_done` wrapper.
- `crates/harness-app/src/workspace/ui/factory_list.rs`: right-click
  handlers, `render_factory_row_menu`, comment.
- `crates/harness-app/src/workspace.rs`, `workspace/construct.rs`: menu
  state.
- `crates/harness-app/src/workspace/render.rs`: backdrop, stale check.
- `CHANGELOG.md`: an Unreleased line.

## Decisions

- **Archived tasks' failed runs can be marked done.** *Assumption*, though
  the screenshot's two rows are both archived, so the request is not met
  without it. This changes the rule that an archived task's runs offer no
  action, for this one action, from the row menu only.
- **Archived and replaced runs use a disk-only history path**, not
  `factory_mark_done`. The archived worktree no longer exists and a
  replaced run's worktree belongs to the later run, so closing tabs,
  aborting a rebase, continuing a chain or draining the queue would be
  wrong there. *Assumption* (technical).
- **No confirm; the menu item acts at once.** *Assumption.* A failed run's
  agent is already stopped, so `MARK_DONE_QUESTION` ("Its agent is stopped
  and the run won't continue") does not describe it, and that confirm lives
  under the run header of the chosen pane, which a right-click does not
  choose. Opening the menu and picking the item is already two deliberate
  steps. Listed in open questions.
- **Failed rows only.** *Assumption*, from "failed factories". Running,
  needs-you, limited and queued runs keep using the header's ⋯ menu with
  its confirm.
- **The menu has only Mark as done.** *Assumption.* No Retry or Stop in it.
- **Right-click does not choose the row.** *Assumption*, as the sidebar's
  task menu does not.
- **Split idea rows get no menu; archived items get no menu; live items
  follow `chain_allows_mark_done` with a disabled item and its reason.**
  *Assumption*, matching the existing Mark as done rules. An archived
  chain's idea bookkeeping (`stopped_chain_done`) is not run on the history
  path, so archived items are left out rather than half handled.
- **A run another instance drives shows the item disabled with the reason**,
  rather than no menu, so the right-click explains itself. *Assumption.*
- **The header ⋯ menu is unchanged**, so an archived run's header still has
  no action. *Assumption*, keeping the change to the list.
- **Marking done is final**; there is no "mark as failed again". As today.

## Validation

- [ ] Right-clicking a Failed row on an archived task (the screenshot's
      case) opens a menu with **Mark as done**; clicking it moves the row to
      **Done**, its line shows `PR #N <state>` (or `marked done by you`
      with no PR), and the `archived ·` label stays.
- [ ] The run's `run.json` on disk is `Completed` with `marked_done_at`
      set; its last attempt keeps its original `Fail` result and finish
      time.
- [ ] Marking an archived run done runs nothing in a worktree, closes no
      tab, starts no queued run and does not adopt the run into
      `self.factory.runs`. The archived cache entry for its task is dropped
      and the board shows the new state without a restart.
- [ ] A Failed newest run of a live task, marked done from its row, behaves
      exactly as the header's Mark as done does (tab closed, left rebase
      aborted, queue drained), minus the confirm.
- [ ] A "replaced by a later run" Failed row marks done through the history
      path and leaves the later run and its worktree untouched.
- [ ] A Failed item out of turn shows **Mark as done** disabled with
      `ITEM_MARK_DONE_NOTE` as its tooltip; in turn it marks done and the
      chain goes on as after the header's Mark as done.
- [ ] A split idea's row, an archived task's item row and every non-Failed
      row get no menu on right-click.
- [ ] A run another instance drives shows the item disabled with
      `Another openOrchestra instance is running it`.
- [ ] When the history path cannot take the lease, nothing changes and the
      note reads `‘<task>’: another openOrchestra instance is running this
      run.`
- [ ] Right-click does not change the selected row. A left click outside the
      menu closes it. The menu disappears if its run leaves Failed while it
      is open.
- [ ] The header's ⋯ menu and its confirm behave as before.
- [ ] Unit tests for `row_mark_done` cover every row of the table above
      (failed live newest, archived, replaced, item in turn, item out of
      turn, archived item, split idea, elsewhere, and a non-Failed state).
- [ ] A unit test for the history path's on-disk step (lease, mark, save)
      with a temp runs dir: a Failed run becomes Completed with
      `marked_done_at`; a lease already held leaves the file unchanged.
- [ ] The doc comments listed under "Comments to update" are reworded.
- [ ] `CHANGELOG.md` has an Unreleased line for the change.
- [ ] App text has no em-dashes or Oxford commas.
- [ ] Build, clippy and tests pass, run from `crates/harness-app` (the root
      workspace build skips it). Do not run `cargo fmt` on the crate.
