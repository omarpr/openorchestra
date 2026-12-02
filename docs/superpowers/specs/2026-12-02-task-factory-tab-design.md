# A Factory tab on factory tasks

Date: 2026-12-02. Status: approved by the owner, 2026-12-02.

## Intent

Owner: "On the first tab of a task, let's have the factory view easily
accessible. Call it factory and use the icon of the factory." Today a task
started with "Run as factory" shows its run only through the Factory page,
which covers the whole center and closes as soon as you click a tab. The run
should be one click away, inside the task, next to its agents.

## Goals

- Every task that has a factory run gets a **Factory** tab, with the factory
  icon (`icons/oo/factory.svg`), as the **first** tab of its tab strip.
- The tab shows that task's run in place: the run header, its graph, and the
  clicked stage's record (attempt tabs, answer and feedback boxes), exactly as
  the Factory page's right side shows them, without the all-runs list.
- Switching to another tab and back keeps the tab's state (chosen run,
  selected stage, attempt, typed answer).
- A task with several runs (an idea's items, or runs started again) gets a
  small run picker in the tab's header; it starts on the newest run
  (`factory_newest_run_id`'s rule).

## Non-goals

- A Factory tab on ordinary tasks (no run links to them; there is nothing to
  show).
- Changing the Factory page (sidebar "Factories"): it stays as it is.
- Starting a run from the tab.

## Decided (owner)

- A real tab with the run in it, not a shortcut that opens the Factory page.
- Built on the same branch as the workflow chat (feat/workflow-chat).

## Design

### The tab

- A new `TabContent::Factory` marker variant (like `Diff`): it draws state the
  workspace owns, keyed by task id. Label "Factory", factory icon (inline svg,
  as the review overview's tab icon is drawn), accent when active.
- **Pinned:** always at index 0 of the task's pane set; no close button and
  ⌘W does nothing on it; it can't be dragged, and nothing can be dropped
  before it; it is not in the "+" menu.
- **Not persisted:** it is derived. When a factory task's pane becomes live
  (`make_pane_live`), a run starts for a task, or a board refresh first lists
  a run for a task whose pane is live (a run another instance started: dev
  and release builds share the run files), the tab is ensured at index 0. So panes.json and its sidecars are untouched (older builds sharing the
  file never see a new kind).
- The pane's first-open behaviour is unchanged otherwise (restored tabs or a
  Shell come after it). When a task's pane is first shown, the active tab is
  what it was (restored), else the Factory tab.

### The run pane

- The run-scoped part of the Factory page (chosen run, selected stage, attempt
  tab, answer and feedback editors, scroll and graph state) becomes its own
  struct, held once by the Factory page and once per task Factory tab. The
  page's handlers act on "the pane they were clicked in" (the page or a task
  tab), not on the single `factory_view` (a key such as
  `RunPaneKey::{Page, Task(task_id)}`).
- The tab renders: header (run title, status, run picker when there is more
  than one run), graph, and the stage record, reusing `render_factory_run`'s
  pieces. Graph width comes from the tab's width (no list column).
- The board refreshes while a Factory tab is visible, as the page does today
  (5 s), sharing one refresh loop with the page.

### The run bar above the tab strip

`render_factory_bar`'s "Open in Factory" now activates the task's Factory tab
(on that run); "Answer" activates it and focuses the answer box. The sidebar's
"Factories" page is unchanged.

### Changelog

One **Added** line under Unreleased: "A task started as a factory run has a
Factory tab first in its tab strip, showing its run, graph and stage records
in place."

## Left to the builder

- The exact shape of the extracted run-pane struct and how handlers find their
  pane; keep the Factory page's behaviour identical (its tests must pass
  unchanged).
- Where the per-task run panes live (a map on the workspace keyed by task id,
  dropped when the task is removed or archived).
- Picker look, following the page's run list rows.
