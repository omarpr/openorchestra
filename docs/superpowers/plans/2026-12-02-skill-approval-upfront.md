# Skill Approval Up Front Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Ask for the verification skill's approval when a run starts, and show the skill (or its changes since the last approval) in place.

**Architecture:** The factory crate saves a snapshot of the approved skill beside `approved.json` and exposes a pure diff against it; the app checks `skill_to_review` at run start and on board refresh, keeps the pending review as live state, and renders one skill card in the run pane for both the early ask and the verify hold.

**Spec:** `docs/superpowers/specs/2026-12-02-skill-approval-upfront-design.md`

## Global Constraints

- Copy verbatim: card title "Verification skill needs your approval"; button "Approve skill" (primary); "Show whole skill"; list badge "Skill to approve".
- `approved.json`'s format is unchanged; snapshots are new files; a snapshot is used only when its hash equals the approved fingerprint.
- Approval stays exact-content (fingerprint). No auto-approval of any kind.
- No new run.json field.
- Only runs whose blueprint has a `verifies: true` stage are asked early.
- `#[cfg]` attributes only; build/test harness-app from `crates/harness-app`; no cargo fmt; implementers don't commit (the controller commits).
- CHANGELOG **Changed**: "A factory run asks you to approve its verification skill as soon as it starts, so verify doesn't have to stop for it, and shows the skill (or what changed in it since you last approved) right in the run."

## Review Focus

1. **Approved early, unchanged at verify.** Expect: verify starts without a hold. → `early_approval_skips_the_verify_hold`.
2. **Approved early, then the repo skill is edited in the worktree.** Expect: verify holds as today. → `edited_after_early_approval_still_holds`.
3. **Snapshot missing or from another version (an older build approved).** Expect: whole skill shown, no diff, no error. → `stale_snapshot_shows_the_whole_skill`.
4. **Blueprint without a verify stage.** Expect: no early card. → `no_early_ask_without_a_verify_stage`.
5. **Kept skill grew by gotchas since the last approval.** Expect: the diff lists only the added lines. → `diff_shows_only_added_gotchas`.

---

### Task 1: Snapshot and diff (factory crate)

**Files:** `crates/factory/src/skills.rs` (`approve_skill` ~:322, `skill_to_review` ~:300, `Approved` ~:265).

**Produces:** `pub fn approved_snapshot(store: &Path, key: &str, source: &str) -> io::Result<Option<String>>` (only when its hash matches the approved fingerprint); `pub struct SkillDiff { pub added: Vec<String>, pub removed: Vec<String>, pub changed_files: Vec<String> }`; `pub fn skill_diff(store: &Path, key: &str, review: &SkillReview) -> io::Result<Option<SkillDiff>>` (`None` without a usable snapshot). `approve_skill` writes the snapshot files.

- [ ] Step 1: Tests: `stale_snapshot_shows_the_whole_skill` (→ `skill_diff` is None), `diff_shows_only_added_gotchas`, `approve_writes_a_snapshot_and_keeps_approved_json_shape`, `repo_skill_lists_changed_sibling_files`.
- [ ] Step 2: Run them: FAIL. Step 3: implement. Step 4: `cargo test -p factory`: PASS.
- [ ] Step 5: The controller reviews and commits `feat(factory): keep the approved verification skill to show what changed`.

### Task 2: Early ask and the in-place card (app)

**Files:** `crates/harness-app/src/workspace/factory.rs` (`start_factory_run` ~:5226, item start, verify start ~:475-491, `factory_approve_skill` ~:7017), `crates/harness-app/src/workspace/ui/factory_view.rs` (run pane rendering; the current Approve skill button ~:1907), `crates/harness-app/src/workspace/ui/factory_list.rs` (row badge), `CHANGELOG.md`.

**Consumes:** Task 1's `skill_diff`, `approved_snapshot`; the factory crate's `skill_to_review`, `approve_skill`.

- [ ] Step 1: Tests: `early_approval_skips_the_verify_hold`, `edited_after_early_approval_still_holds`, `no_early_ask_without_a_verify_stage`, plus a pure test that the list row shows "Skill to approve" only for a pending early review.
- [ ] Step 2: Run them: FAIL. Step 3: implement (one skill card component for both early and late, Markdown via the app's `markdown` crate use as in factory_record.rs). Step 4: `cargo test` + clippy -D warnings + `cargo build`: PASS.
- [ ] Step 5: The controller reviews and commits `feat(app): ask for the verification skill when a run starts, and show it in place`.
