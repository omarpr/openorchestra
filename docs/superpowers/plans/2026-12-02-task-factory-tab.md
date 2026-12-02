# Task Factory Tab Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Tasks with a factory run get a pinned first "Factory" tab that shows their run (header, graph, stage record) in place.

**Architecture:** Extract the Factory page's run-scoped state into a `RunPane` held by the page and by each task's Factory tab; handlers address a pane by `RunPaneKey`. A `TabContent::Factory` marker tab, pinned at index 0 and derived (not persisted), draws the task's `RunPane`.

**Tech Stack:** Rust, gpui (zed fork), the app's factory board/run state.

**Spec:** `docs/superpowers/specs/2026-12-02-task-factory-tab-design.md`

## Global Constraints

- Tab label "Factory"; icon `icons/oo/factory.svg`.
- The Factory tab exists only for tasks with a factory run (a `factory_board` entry with that `task_id`, or a live run for it).
- Pinned: index 0, no close button, ⌘W does nothing on it, not draggable, nothing dropped before it, not in the "+" menu.
- Not persisted: panes.json and its sidecars are unchanged.
- The Factory page (sidebar "Factories") behaves exactly as before; its existing tests pass unchanged.
- Windows CI must stay green: `#[cfg]` attributes, never `cfg!(windows…)` outside `platform.rs`.
- Build/test harness-app from `crates/harness-app`; never run `cargo fmt` there.
- Implementer subagents do NOT commit.
- CHANGELOG **Added** line, verbatim: "A task started as a factory run has a Factory tab first in its tab strip, showing its run, graph and stage records in place."

## Review Focus

1. **A task archived or deleted while its Factory tab is active.** Expect: the run pane is dropped, no panic, the pane's next tab (or Shell) becomes active. → Task 2 test `factory_tab_gone_with_its_task`.
2. **Restored panes.json with tabs, then the Factory tab is ensured.** Expect: Factory at index 0, the restored active tab stays active. → Task 2 test `ensure_factory_tab_keeps_restored_active`.
3. **Dragging a tab onto index 0.** Expect: it lands at index 1. → Task 2 test `move_tab_never_passes_the_factory_tab`.
4. **Closing every other tab.** Expect: the Factory tab remains and is active; no Shell is forced. → Task 2 test `closing_the_last_other_tab_leaves_factory`.
5. **Two runs for one task; the page and the tab choose different runs.** Expect: each keeps its own choice. → Task 1 test `page_and_task_panes_choose_independently`.

---

### Task 1: Extract the run pane

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs` (state at ~:312, `open_factory_view` ~:733, `render_factory_run` ~:1523, handlers ~:1643, :1993-2251), `crates/harness-app/src/workspace/ui/factory_record.rs` (~:667), `crates/harness-app/src/workspace.rs` (~:829)

**Interfaces:**
- Produces: `pub(crate) struct RunPane { pub chosen: Option<String>, … }` (the run-scoped fields moved out of `FactoryView`), `pub(crate) enum RunPaneKey { Page, Task(String) }`, `HarnessWorkspace::run_pane_mut(&mut self, key: &RunPaneKey) -> Option<&mut RunPane>`, `HarnessWorkspace.task_run_panes: HashMap<String, RunPane>`; `render_factory_run` takes a `&RunPane` and its `RunPaneKey` (handlers capture the key).
- `FactoryView` keeps the list, the board refresh, and a `RunPane` for the page.

- [ ] **Step 1:** Write `page_and_task_panes_choose_independently` (pure: two `RunPane`s over one board with two runs for a task; choosing on one leaves the other).
- [ ] **Step 2:** Move the fields and re-point every handler through `run_pane_mut(&key)`. No behaviour change on the page.
- [ ] **Step 3:** Run `cd crates/harness-app && cargo test` and `cargo clippy --all-targets -- -D warnings`. Expected: all pass, including every existing factory_view/factory_record test unchanged.
- [ ] **Step 4:** The controller reviews and commits `refactor(app): the factory run pane can live outside the Factory page` (implementers don't commit).

---

### Task 2: The pinned Factory tab

**Files:**
- Modify: `crates/harness-app/src/workspace.rs` (`TabContent` :131, `kind_tag` :360, `PaneSet` :626), `crates/harness-app/src/workspace/state/tabs.rs` (`open_tab`, `move_tab` :424, `request_close_tab` :442, `close_tab` :490/:579, `restore_tabs`, `restored_active` :1553, `focus_active_pane` ~:1130), `crates/harness-app/src/workspace/state.rs` (`make_pane_live` :262-302), `crates/harness-app/src/workspace/tab_look.rs` (`tab_label` :130, `tab_menu_entries` :177), `crates/harness-app/src/workspace/ui/center.rs` (`tab_face` :466, `render_tab` :498, close button :620, drop :600)

**Interfaces:**
- Produces: `TabContent::Factory`; `HarnessWorkspace::ensure_factory_tab(&mut self, task_id: &str, cx)`; pure helpers `pinned_count(&PaneSet) -> usize`, `clamp_drop_index(&PaneSet, to: usize) -> usize`; `task_has_factory_run(&self, task_id: &str) -> bool`.

- [ ] **Step 1: Write failing tests:** `ensure_factory_tab_keeps_restored_active`, `move_tab_never_passes_the_factory_tab`, `closing_the_last_other_tab_leaves_factory`, `factory_tab_not_closable` (request_close_tab / ⌘W on it is a no-op), `factory_tab_not_persisted` (`kind_tag` → None / no record), `factory_tab_not_in_menu`, `factory_tab_gone_with_its_task`, `no_factory_tab_without_a_run`, `factory_tab_added_when_a_refresh_lists_a_run_for_an_open_task`.
- [ ] **Step 2:** Run them. Expected: FAIL.
- [ ] **Step 3:** Implement: the variant and every exhaustive match; ensure at index 0 in `make_pane_live` (after restore), when `start_factory_run` creates a run, and when a board refresh (`factory_board_loaded`) first lists a run for a task whose pane is live; pinned rules; label "Factory" and the factory icon in `tab_face`; render a placeholder in center.rs (Task 3 fills it).
- [ ] **Step 4:** Run `cargo test` + clippy. Expected: PASS, clean.
- [ ] **Step 5:** The controller reviews and commits `feat(app): a pinned Factory tab on factory tasks` (implementers don't commit).

---

### Task 3: The run in the tab

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/center.rs` (content switch :59, `render_factory_bar` :201-257), `crates/harness-app/src/workspace/ui/factory_view.rs` (graph width :1513, board refresh loop), `CHANGELOG.md`

**Interfaces:**
- Consumes: Task 1's `RunPane`/`RunPaneKey`/`render_factory_run`; Task 2's `TabContent::Factory`.
- Produces: `render_task_factory_tab(&self, task_id, hx, window, cx) -> AnyElement`; `task_runs(&self, task_id) -> Vec<BoardEntry>` (newest first); `activate_factory_tab(&mut self, task_id, run_id: Option<&str>, focus_answer: bool, window, cx)`.

- [ ] **Step 1: Write failing tests:** `task_runs_newest_first_for_the_task_only`; `factory_bar_opens_the_tab` (pure: the bar's action resolves to `activate_factory_tab` with the run id, not `open_factory_view`); `graph_width_without_list` (the tab's width minus no list column).
- [ ] **Step 2:** Run them. Expected: FAIL.
- [ ] **Step 3:** Implement the tab body (header with run picker when `task_runs` has more than one, graph, record), the shared board refresh while a Factory tab or the page is visible, the bar's "Open in Factory" / "Answer" routing, and the CHANGELOG line.
- [ ] **Step 4:** Run `cargo test` + clippy, and `cargo build`. Expected: PASS, clean.
- [ ] **Step 5:** The controller reviews and commits `feat(app): the Factory tab shows the task's run in place` (implementers don't commit).
