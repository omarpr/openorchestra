# Mark Run Done Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** A factory run can be marked done by hand from its ⋯ menu.

**Architecture:** `Run::mark_done(bp, now) -> Step` in the factory crate (state → Completed, attempt ended by you, `marked_done_at`); the app's `factory_mark_done` closes the agent tab, cleans an unsplit idea's items, saves, and continues a chain as a completion does; the ⋯ menu gets the item with a confirm.

**Spec:** `docs/superpowers/specs/2026-12-02-mark-run-done-design.md`

## Global Constraints

- Copy verbatim: menu "Mark as done"; confirm "Mark this run as done? Its agent is stopped and the run won't continue." with "Cancel" / "Mark as done"; header "Done · marked by you"; attempt "Ended by you".
- `marked_done_at` is `#[serde(default)]`; a run.json without it still loads.
- Nothing pushes, opens/changes a PR, or touches the worktree.
- `#[cfg]` attributes only; build/test harness-app from `crates/harness-app`; no cargo fmt; implementers do NOT commit.
- CHANGELOG **Added**: "Mark a stuck factory run as done from its ⋯ menu; it closes the run without counting it as failed."

## Review Focus

1. **A run mid-stage with a live agent tab.** Expect: the tab closes, state Completed, no failure recorded. → `mark_done_running_closes_attempt`.
2. **An idea awaiting split approval.** Expect: its items on disk are removed. → `mark_done_unsplit_idea_drops_items`.
3. **An item of a chain with a held next item.** Expect: the next item starts as after a normal completion. → `mark_done_item_lets_chain_continue`.
4. **Old run.json without the field, and a marked run read back.** Expect: both load; the marked one keeps its stamp. → `marked_done_round_trips`.
5. **Already Completed / a Split idea.** Expect: no menu item; `mark_done` is a no-op (Step::Park). → `mark_done_not_offered_when_done_or_split`.

---

### Task 1: Mark as done

**Files:** `crates/factory/src/run.rs` (`Run`, `StageResult`, `Run::stop` ~:472 as the model), `crates/harness-app/src/workspace/factory.rs` (`factory_stop` ~:9153, `stop_run` ~:2882), `crates/harness-app/src/workspace/ui/factory_view.rs` (`HeaderControls` ~:520, ⋯ menu ~:2040, header status), `crates/harness-app/src/workspace/ui/factory_record.rs` / `factory_graph.rs` (attempt label/colour), `CHANGELOG.md`.

**Interfaces — produces:** `Run::mark_done(&mut self, bp: &Blueprint, now: &str) -> Step`; `Run.marked_done_at: Option<String>`; `HeaderControls.mark_done: bool`; `HarnessWorkspace::factory_mark_done(&mut self, run_id: &str, window, cx)`.

- [ ] Step 1: Write the five Review Focus tests (factory-crate tests for the pure parts; app pure helpers for menu visibility and chain continuation).
- [ ] Step 2: Run them; expected FAIL.
- [ ] Step 3: Implement as the spec says (the ended attempt is a `Fail` with `ENDED_REASON`, no new `StageResult` variant; graph colours it neutral).
- [ ] Step 4: `cargo test -p factory`; from `crates/harness-app`: `cargo test`, `cargo clippy --all-targets -- -D warnings`. Expected: pass, clean.
- [ ] Step 5: The controller reviews and commits `feat(app): mark a factory run as done` (implementers don't commit).
