# Factory view redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Factory view say each thing once, show whether a stage is alive, and let you stop, pause, resume and nudge a run, following the owner-approved mockup (Design canvas "Factory view — UI fixes", 2026-11-27).

**Architecture:** New run controls go in the `factory` crate's pure state machine (`Run::stop`, `pause`, `resume`, `nudge`) with the app doing the side effects (closing a tab, pressing Esc, typing a fixed line) in `workspace/factory.rs`. The view changes are restyles of the existing gpui elements in `workspace/ui/factory_*.rs`, with the text they show computed by pure, tested helpers in `workspace/factory_board.rs`. Sidebar changes are in `workspace/ui/sidebar.rs` and `workspace/ui/conductor.rs`.

**Tech Stack:** Rust, gpui, tmux (`send-keys`), serde.

**Spec:** this file, "Design" below. It amends `docs/superpowers/specs/2026-11-26-factory-m2-factory-view-design.md`; where they differ, this file wins (the owner's rulings of 2026-11-27).

## Design (owner rulings, 2026-11-27)

The owner picked from a mockup and four questions:

- **Run list column stays** (layout A), restyled: each row gets a stage progress bar and labelled times; counts are not repeated.
- **No live terminal copy.** The empty space under the record shows activity instead: "Agent working", "Quiet for 3m" (amber once the app would nudge), "Paused", from the idle timer the app already keeps.
- **Stage boxes keep the agent icon only** (no agent name line).
- **Stop, Pause/Resume and Nudge are built for real.**
  - **Stop** ends the run as Failed with the reason `stopped by you`, after closing the stage's agent tab. It is listed under Failed and **Retry** restarts the stage. No new `RunState` variant, so older builds still read the run.
  - **Pause** interrupts the agent now: the app presses Esc in the stage's tab and marks the run paused. While paused the app never nudges the agent or parks it as idle. **Resume** types one fixed line (below) and clears the mark.
  - **Nudge** types the same fixed line the automatic nudge types today and counts it on the attempt.
  - Only fixed lines naming app-built paths are ever typed (M1's rule).
- **Sidebar is in scope:** STATS moves to the bottom of the sidebar and CPU reads in cores (`12.5 cores`); the conductor's collapsed badge says what a factory run needs from you ("ui-polish: spec ready for approval") and opens the Factory view on that run, instead of repeating the running count.

**(my call)** items:
- A result that arrives while paused is applied as usual and clears the pause: the stage was already done.
- Retry, approve, feedback and answers clear the pause (a new attempt or route starts unpaused).
- Pause is offered only while `Running` and the app has tmux; without tmux it is disabled with the tooltip "Pausing needs tmux".
- Stop is in the header's **⋯** menu with Retry stage; Open terminal, Nudge and Pause/Resume are header buttons.
- The header's title is the task name; the request goes under it, clamped to two lines, with "Show full request" / "Show less".
- Skip routes not taken are hidden until **Show skip routes** is on (per view, not persisted). Taken routes and loops always show.
- The open stage is drawn with a neutral filled background (`hx.surface2`) and a 1 px `hx.border2` edge, never the accent, so "selected" no longer looks like "running".
- Status words are sentence case everywhere in the view: `Running`, `Needs you`, `Needs approval`, `Paused`, `Failed`, `Done`, `Not reached`; group headers read `Needs you (1)`.

Fixed lines (exact copy):
- Nudge (unchanged): `You have not written your openOrchestra factory result yet. When this stage is done, write it to {result} as described in {prompt}.`
- Resume: `Carry on with this openOrchestra factory stage. When it is done, write your result to {result} as described in {prompt}.`

## Global Constraints

- Build and test harness-app from `crates/harness-app` itself; the root `cargo` run skips it.
- Never run `cargo fmt` in harness-app.
- `cargo test` and `cargo clippy --all-targets -- -D warnings` in the repo root and, separately, in `crates/harness-app`.
- New `Run` fields are `#[serde(default)]`; no new `RunState` variants.
- Commits stay on `feat/software-factory`. Every user-visible commit adds or amends a CHANGELOG Unreleased line. Factory lines amend the single factory **Added** set (the factory never shipped); sidebar changes go under **Changed**.
- Visual check only in an isolated scratch app (own HOME, short `/tmp` `TMUX_TMPDIR`, `TMUX` unset), never the owner's running app.

## Review Focus

1. A paused agent sits idle past `STALL_AFTER` (45 s): it must not be nudged or parked. Task 2 test `tick_never_nudges_or_parks_a_paused_run`.
2. Stop during the foreman (handoff) stage: the app's in-flight push later calls `foreman_done`; it must not revive the run. Task 1 test `foreman_done_after_stop_parks`.
3. A run.json written before this change (no `paused`) loads, and one written by this build loads in older builds (unknown field ignored). Task 1 test `a_run_without_paused_loads`.
4. Nudge or Resume when the agent has exited and the tab is a shell: the line must not be typed. `type_into_stage` already checks; Task 2 routes both through it, and test `resume_line_names_only_app_paths` pins the copy.
5. A run driven by another openOrchestra instance shows no Stop/Pause/Nudge buttons. Task 4 uses `factory_acts_here`, as the record's controls do.

---

### Task 1: Stop, pause, resume and nudge in the state machine

**Files:**
- Modify: `crates/factory/src/run.rs` (struct `Run`, `impl Run`, tests)

**Interfaces:**
- Produces:
  - `pub const STOPPED_REASON: &str = "stopped by you";`
  - `Run.paused: bool` (`#[serde(default)]`)
  - `pub fn stop(&mut self, now: &str) -> Step` — valid while `is_active()`; finishes the current attempt with `StageResult::Fail { reason: STOPPED_REASON }` (keeping an existing result if it has one), sets `Failed { stage, reason: STOPPED_REASON }`, clears `paused`, returns `Step::Fail`; `Step::Park` and no change otherwise.
  - `pub fn pause(&mut self) -> bool` — `true` and `paused = true` only while `Running` and not already paused.
  - `pub fn resume(&mut self) -> bool` — `true` and `paused = false` only while paused and `Running`.
  - `pub fn nudge(&mut self) -> bool` — while `Running` (not paused) or `is_stalled()`: `nudges += 1` on the current attempt, `true`.
  - `pub fn is_stopped(&self) -> bool` — `Failed` with `STOPPED_REASON`.
  - `begin` and `route` clear `paused`; `apply_result` clears it.

- [ ] **Step 1: Write the failing tests** in `run.rs`'s test module:
  - `stop_fails_a_running_run_and_its_attempt`: running triage → `stop("200")` returns `Step::Fail`; state `Failed { stage: "triage", reason: "stopped by you" }`; attempt result `Fail { reason: "stopped by you" }`, `finished_at == Some("200")`; `is_stopped()`.
  - `stop_works_while_awaiting_approval_and_needs_you`; `stop_on_a_completed_or_failed_run_parks` (state unchanged).
  - `foreman_done_after_stop_parks`: run at handoff, `stop`, then `foreman_done(..)` returns `Step::Park` and state stays `Failed`.
  - `retry_after_stop_starts_a_new_attempt`: `retry` → `Step::Start { stage: "triage", attempt: 2 }`.
  - `pause_only_while_running`, `resume_only_while_paused`, `a_result_while_paused_clears_it`, `retry_clears_paused`.
  - `nudge_counts_on_the_current_attempt` (running and stalled); `nudge_while_paused_is_refused`.
  - `a_run_without_paused_loads`: deserialize a run JSON with no `paused` key → `paused == false`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p factory run::tests` (repo root)
Expected: FAIL, `no method named stop` and friends.

- [ ] **Step 3: Implement** the Interfaces above in `run.rs`.

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p factory` then `cargo clippy -p factory --all-targets -- -D warnings`
Expected: all pass, no warnings.

- [ ] **Step 5: Commit** `feat(factory): stop, pause, resume and nudge a run` (no CHANGELOG line yet; Task 2 adds the user-visible one).

### Task 2: The app's run controls

**Files:**
- Modify: `crates/harness-app/src/tmux.rs` (add `send_key`)
- Modify: `crates/harness-app/src/workspace/factory.rs` (`TickView`, `tick_decision`, `factory_tick_run`, new `factory_*` controls, tests)
- Modify: `CHANGELOG.md`

**Interfaces:**
- Consumes: Task 1's `Run` methods.
- Produces:
  - `pub fn send_key(session: &str, key: &str) -> bool` in `tmux.rs`: `send-keys -t <session> <key>` (a key name, no `-l`), bounded by `SEND_KEYS_TIMEOUT`.
  - `TickView.paused: bool`; `tick_decision` returns `Wait` instead of `Nudge` or `Park(NoResult)` when `paused` (closed tab and exited agent still park).
  - `pub(crate) fn nudge_line(result: &Path, prompt: &Path) -> String` and `pub(crate) fn resume_line(result: &Path, prompt: &Path) -> String`, with the exact copy in "Fixed lines"; the tick's automatic nudge uses `nudge_line`.
  - On `HarnessWorkspace`, each guarded by `factory_actionable` and `held()` like `factory_retry`, each saving the run:
    - `pub(crate) fn factory_stop(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>)` — closes the current attempt's tab (`close_tab_in`), then `run.stop`, then `apply_factory_step`.
    - `pub(crate) fn factory_pause(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>)` — `run.pause()`, then off the UI thread checks the agent is alive (`state::tmux_agent_alive`) and `send_key(session, "Escape")`; if not alive, undoes the pause (`resume`) and lets the normal tick park it.
    - `pub(crate) fn factory_resume(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>)` — `run.resume()`, resets `idle_since`, `type_into_stage(resume_line(..))`.
    - `pub(crate) fn factory_nudge(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>)` — `run.nudge()`, resets `idle_since`, `type_into_stage(nudge_line(..))`.
    - `pub(crate) fn factory_quiet_for(&self, run_id: &str) -> Option<Duration>` — `idle_since` elapsed for a run this instance drives.
    - `pub(crate) fn factory_can_pause(&self) -> bool` — `self.has_tmux`.

- [ ] **Step 1: Write the failing tests** in `factory.rs`'s test module:
  - `tick_never_nudges_or_parks_a_paused_run`: `TickView { idle_for: Some(10 min), nudges: 0, paused: true, tab_open: true, reported: true, reported_before: true, .. }` → `Wait`; same with `nudges: 1` → `Wait`.
  - `a_paused_run_still_parks_when_its_tab_closes`: `paused: true, tab_open: false` → `Park(StallCause::TabClosed)`.
  - `resume_line_names_only_app_paths`: `resume_line(Path::new("/w/.harness/factory/r/triage-1/result.json"), Path::new("/w/.harness/factory/r/triage-1/prompt.md"))` equals the exact copy with those paths.
  - `nudge_line_is_unchanged` with the existing copy.

- [ ] **Step 2: Run them to see them fail**

Run (in `crates/harness-app`): `cargo test factory::tests`
Expected: FAIL, unknown field `paused` / functions missing.

- [ ] **Step 3: Implement** the Interfaces above. `factory_tick_run` fills `TickView.paused` from `live.run.paused`.

- [ ] **Step 4: Run them to see them pass**

Run (in `crates/harness-app`): `cargo test factory` then `cargo clippy --all-targets -- -D warnings`
Expected: pass, no warnings.

- [ ] **Step 5: CHANGELOG** — add to the factory **Added** set: `- Stop, pause, resume or nudge a factory run from the Factory view: Stop ends it (Retry restarts the stage), Pause interrupts the agent, Resume and Nudge tell it to carry on.`

- [ ] **Step 6: Commit** `feat(app): stop, pause, resume and nudge factory runs`.

### Task 3: Labels the view shows (pure helpers)

**Files:**
- Modify: `crates/harness-app/src/workspace/factory_board.rs` (helpers and tests)
- Modify: `crates/harness-app/src/workspace/ui/factory_list.rs` (`group_label`), `crates/harness-app/src/resource_monitor.rs` (`fmt_cores`)

**Interfaces:**
- Produces:
  - `stage_status(run, stage) -> String` now reads `Done · 55s`, `Done`, `Running · 5h 24m` (current attempt's elapsed, from `now_secs`; signature gains `now_secs: u64`), `Paused`, `Needs approval`, `Needs you`, `Failed`, `Stopped`, `Not reached`; ` · N attempts` appended as today.
  - `pub(crate) fn attempt_times(a: &StageAttempt, now_secs: u64, offset_secs: i32) -> String` — unfinished: `started 11:34pm · 5h 24m so far`; finished: `11:34pm → 4:58am · 5h 24m`.
  - `pub(crate) fn quiet_count(n: u32, what: &str) -> (String, bool)` — `("no corrections", false)` for 0, `("2 nudges", true)` otherwise (the bool says whether to highlight). Replaces `counted` in `factory_record.rs`.
  - `pub(crate) enum Activity { Working, Quiet(u64), Overdue(u64), Paused }` and `pub(crate) fn activity(run: &Run, quiet_for: Option<Duration>) -> Option<Activity>` — `None` unless `Running`; `Paused` when `run.paused`; `Overdue(secs)` once quiet ≥ 45 s (`STALL_AFTER`), `Quiet(secs)` below it, `Working` with no idle time. `pub(crate) fn activity_text(a: Activity) -> String`: `Agent working`, `Quiet for 12s`, `Quiet for 3m — a nudge is due`, `Paused`.
  - `group_header` reads `Needs you (1)`, `Running (1)`, `Failed (2)`, `Done (4)`; `group_label` sentence case.
  - `pub(crate) fn progress_label(bp: &Blueprint, run: &Run) -> String` — `implement · 3 of 4` while active (current stage, its column among `chip_marks`), empty otherwise.
  - `pub fn fmt_cores(pct: f32) -> String` — `12.5 cores`, `1 core` at 100%, `0.3 cores`; one decimal, trailing `.0` dropped.

- [ ] **Step 1: Write the failing tests**: update the existing `stage_status` and `group_header` tests to the new copy; add `attempt_times_running_and_finished` (stamps `"1000"` → now `20440`: `started … · 5h 24m so far`), `quiet_count_dims_zero`, `activity_states` (paused, 12 s quiet, 3 min overdue, working, not running → `None`), `progress_label_counts_columns` (default blueprint at implement → `implement · 3 of 4`), `fmt_cores_values` (1250 → `12.5 cores`, 100 → `1 core`, 30 → `0.3 cores`, 0 → `0 cores`).

- [ ] **Step 2: Run them to see them fail** — `cargo test factory_board` and `cargo test resource_monitor` in `crates/harness-app`. Expected: FAIL.

- [ ] **Step 3: Implement** the Interfaces above; update `stage_status` callers to pass `now_secs()`.

- [ ] **Step 4: Run them to see them pass** — same commands, then clippy. Expected: pass.

- [ ] **Step 5: Commit** `feat(app): clearer Factory status words, attempt times and activity` (CHANGELOG: amend the Factory view line in **Added** to mention "whether a stage's agent is working, quiet or paused").

### Task 4: Run header and graph

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs` (`FactoryView`, `render_factory_header`, `render_factory_graph`, `request_preview`)
- Modify: `crates/harness-app/src/workspace/ui/factory_graph.rs` (filter for untaken skip edges)

**Interfaces:**
- Consumes: Task 2's controls and `factory_can_pause`; Task 3's `stage_status`, `group_label`.
- Produces:
  - `FactoryView.show_skip_routes: bool`, `FactoryView.menu_open: bool`.
  - `pub(crate) fn hide_untaken_skips(l: &mut Layout, taken: &[(String, String)])` in `factory_graph.rs`: drops forward edges from `l` that span more than one column and are not in `taken` (the run's `Run::path` pairs).
  - `REQUEST_LINES` becomes `2`.

- [ ] **Step 1: Write the failing tests**: `request_preview` tests updated for two lines; `hide_untaken_skips_keeps_taken_and_adjacent` in `factory_graph.rs` (default blueprint, run triage→spec→implement: the triage→handoff and spec→handoff skips go, triage→spec stays, an untaken adjacent edge stays).
- [ ] **Step 2: Run them to see them fail** — `cargo test factory_graph factory_view` in `crates/harness-app`.
- [ ] **Step 3: Implement**:
  - Header row 1: task name (`text_xl`, semibold) and the state pill (`Running · implement`, `Paused · implement`, `Needs approval · spec`, …, group colour). Right side, only when `factory_acts_here(run_id)`: **Open terminal** (the current attempt's tab, as the record's Tab button does; disabled "tab closed" when gone), **Nudge** (while Running or stalled), **Pause**/**Resume** (Running; disabled with "Pausing needs tmux" when `!factory_can_pause()`), and **⋯** toggling `menu_open`, a small absolute panel with **Retry stage** (NeedsYou/Failed) and **Stop run** (`hx.red` text, while active). Clicking outside or an item closes it. Every icon-only button has an `aria_label`.
  - Row 2: the existing meta line. Row 3: `REQUEST` label and the request clamped to two lines with "Show full request" / "Show less".
  - Graph: a header line `PIPELINE · 3 OF 4` (from `progress_label`'s count, omitted when not active) and a **Show skip routes** quiet toggle; edges pass through `hide_untaken_skips` unless the toggle is on. The open stage gets `hx.surface2` fill and a 1 px `hx.border2` edge (the current stage keeps its 2 px state colour edge over it).
- [ ] **Step 4: Run tests and clippy** in `crates/harness-app`. Expected: pass.
- [ ] **Step 5: Commit** `feat(app): Factory run header with run controls, and a calmer graph` (CHANGELOG: amend the Factory view line: "with its controls in the header").

### Task 5: Stage record and run list

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_record.rs` (`render_factory_record`, `render_factory_attempt`)
- Modify: `crates/harness-app/src/workspace/ui/factory_list.rs` (`render_factory_list`, `render_factory_row`)

**Interfaces:**
- Consumes: Task 3's `attempt_times`, `quiet_count`, `activity`, `activity_text`, `progress_label`, `group_header`; Task 2's `factory_quiet_for`.

- [ ] **Step 1: Write the failing test** in `factory_list.rs`: `a_running_row_line_has_its_progress` — the row's second line for the default blueprint at implement is `implement · 3 of 4` and its right-aligned time is labelled `7h 12m total`.
- [ ] **Step 2: Run it to see it fail** — `cargo test factory_list`.
- [ ] **Step 3: Implement**:
  - Record attempt facts: `#1`, `attempt_times`, `quiet_count` for corrections and nudges (dim when zero), outcome. Buttons: **Open terminal** (was "Tab"; "tab closed" unchanged), **Prompt**, **Inputs**, **Result** drawn as tabs: the expanded ones get a 2 px `hx.accent` underline and `hx.tx0` text.
  - Under the current running attempt, an activity line from `activity(run, factory_quiet_for(run_id))`: `Working` in `hx.tx1`, `Quiet` in `hx.tx2`, `Overdue` in `hx.amber`, `Paused` in `hx.amber` with a pause glyph.
  - List header: `FACTORY` alone (the group headers carry the counts). Rows: a 4 px segmented bar from `chip_marks` (green visited, state colour current, `hx.border2` not reached) between the title and the line while active; the line from `row_line` (Running shows `progress_label`); the right-aligned time reads `7h 12m total` while active.
- [ ] **Step 4: Run tests and clippy** in `crates/harness-app`.
- [ ] **Step 5: Commit** `feat(app): Factory record shows activity and tabs; run rows show progress` (CHANGELOG: amend the Factory view line: "each run's progress").

### Task 6: Sidebar stats and the conductor's job

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/sidebar.rs` (`render_sidebar`, `render_resource_band`, `stats_summary`)
- Modify: `crates/harness-app/src/workspace/ui/conductor.rs` (collapsed badge)
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs` (`factory_waiting_summary`)

**Interfaces:**
- Consumes: Task 3's `fmt_cores`; `row_line`.
- Produces: `pub(crate) fn factory_waiting_summary(&self) -> Option<(String, String)>` on `HarnessWorkspace` — the newest board entry in `Group::NeedsYou` as `(run_id, "<task>: <row_line>")`.

- [ ] **Step 1: Write the failing test**: `waiting_badge_text` for a pure helper `pub(crate) fn waiting_text(task: &str, line: &str) -> String` → `ui-polish: spec ready for approval`.
- [ ] **Step 2: Run it to see it fail.**
- [ ] **Step 3: Implement**:
  - STATS header and band move to the bottom of the sidebar column, under ARCHIVED (in both the no-projects and the normal branch); its collapse state and key `STATS` unchanged. The band's CPU value and the collapsed summary use `fmt_cores`; the per-worktree tooltip keeps `fmt_cpu`.
  - Conductor badge: when `factory_waiting_summary()` is `Some`, the collapsed badge shows its text with an amber dot (no spinner) and clicking it calls `open_factory_view(Some(run_id), …)`; otherwise "N agents working" as today.
- [ ] **Step 4: Run tests and clippy** in `crates/harness-app`.
- [ ] **Step 5: CHANGELOG** under **Changed**: `- The sidebar's CPU and memory stats sit at its bottom, with CPU in cores.` and `- The conductor's badge says which factory run needs you and opens it.`
- [ ] **Step 6: Commit** `feat(app): stats at the sidebar's foot and a conductor badge for factory runs`.

### Task 7: Live check and docs

- [ ] **Step 1:** Full checks: `cargo test && cargo clippy --all-targets -- -D warnings` in the repo root and in `crates/harness-app`.
- [ ] **Step 2:** Scratch app (isolated per Global Constraints): start a run on a sandbox repo; screenshot the view while implement runs; Pause (the agent stops, the header says Resume, no nudge after 45 s), Resume, Nudge (count goes to 1), Stop (Failed, `stopped by you`, Retry works); check the sidebar foot and the conductor badge with a run awaiting approval.
- [ ] **Step 3:** In the M2 design doc, add a pointer under "Polish pass" to this file's Design section, and mark the live-copy non-goal as unchanged (owner, 2026-11-27). In `docs/superpowers/plans/2026-11-26-factory-m2-factory-view.md` fix three stale lines: `display_stamp` (≈:406) now reads `4:55am` / `Nov 26, 9:46pm`, not 24-hour; the header order (≈:690) is now pill, repo · task · workflow · started · running for; the CHANGELOG "Changed" line it names (≈:694) no longer exists.
- [ ] **Step 4: Commit** `docs(factory): the Factory view redesign follows the owner's 2026-11-27 rulings`.

### Task 8: Answer drafts survive reopening the view

Reported by the M2 review (2026-11-27): drafts of open-question answers are lost when the Factory view is reopened and the remembered run is the first-listed one (the usual case: a run waiting with questions sits at the top in "Needs you").

Trace at 4ae579f: `open_factory_view` calls `reload_factory_board`, whose `factory_choose(first_listed)` moves the run's draft out of `FactoryDrafts` into the view. The opening branch then calls `factory_choose(first)` again; `changing` is false, so `draft` is `None`, but `FactoryView::choose` still resets `restored_answers` and `answers`, so the answers are rebuilt from the recommendations and the draft is gone.

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs` (`factory_choose`, tests)

**Interfaces:**
- Behaviour: `factory_choose(run_id)` with the run already chosen (`!changing`) leaves the view untouched (no `view.choose`).

- [ ] **Step 1: Write the failing test** `choosing_the_chosen_run_keeps_its_restored_answers`: a `FactoryView` whose chosen run has restored answers (a non-recommended choice and "Other…" text); choosing the same run again leaves `restored_answers`/`answers` as they were. Test at the level of the pure `FactoryView` state if `factory_choose` needs a window; if it can't be tested without gpui, test the extracted decision `fn should_choose(current: Option<&str>, next: Option<&str>) -> bool`.
- [ ] **Step 2: Run it to see it fail** — `cargo test factory_view` in `crates/harness-app`.
- [ ] **Step 3: Implement**: skip `view.choose` when `!changing`.
- [ ] **Step 4: Run tests and clippy** in `crates/harness-app`.
- [ ] **Step 5: Commit** `fix(app): answer drafts survive reopening the Factory view` (no CHANGELOG line: the factory hasn't shipped and drafts are part of the existing Added set).

### Task 9: Factories icon (owner request mid-run, 2026-11-27) — done

The sidebar entry reads **Factories** with a small saw-tooth factory icon (`crates/harness-app/icons/factory.svg`, served as `icons/oo/factory.svg`) before it. Commit 5ec397b.

### Task 10: Lines typed into Codex are submitted (found in the live check) — done

`tmux::send_keys` waits 300 ms (`ENTER_AFTER_TEXT`) between the text and Enter: Codex took an Enter that came at once as part of a paste and left the line unsent. Checked live with a Codex spec stage. Commit c6f94be.
