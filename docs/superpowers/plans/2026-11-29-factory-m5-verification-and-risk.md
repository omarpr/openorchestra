# Factory milestone 5: verification and risk — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every factory PR carries proof that the change works on the running app and a merge-risk verdict. A high-risk or unproven PR stays a draft and its run is flagged in Needs you, without stopping a split idea's chain.

**Architecture:**
- `crates/factory`:
  - the `verifies` stage key;
  - the `verify` stage in both built-ins, with its prompt, the skill template and Warp's merge-risk skill;
  - the run's `held` reason, and run transitions for holding, releasing, retrying from a hold and re-verifying;
  - a pure `skills` module for the kept verification skill.
- `crates/forge`: attachments on `gh pr create`/`gh pr edit`.
- The app:
  - prepares the skills and a port at the verify launch;
  - after verify finishes, reads the branch's change id and saves the skill, then routes;
  - applies the hold rule at handoff;
  - shows risk and proof in the Factory view, the stage record and the held run's actions.

**Tech Stack:** Rust, serde, GPUI, gh 2.106.0's `--attach`.

**Spec:** `docs/superpowers/specs/2026-11-29-factory-m5-verification-and-risk-design.md` (binding).

## Global Constraints

- **Branch:** all work on `feat/software-factory`. No new branch, worktree, push or PR.
- **Formatting and checks:**
  - `crates/factory` and `crates/forge` stay `cargo fmt`-clean.
  - Never run `cargo fmt` in `crates/harness-app`.
  - Build and test harness-app from its own directory: `cargo test && cargo clippy --all-targets -- -D warnings`.
  - No `cfg!(windows…)` outside platform.rs.
- **Compatibility:**
  - New fields get `#[serde(default)]`, and new blueprint keys are optional.
  - Existing runs, saved workflows and drafts load unchanged.
  - A workflow with no `verifies` stage behaves exactly as today, and its runs are never held.
- **Fixed copy (verbatim):**
  - Hold reasons: `Merge risk high`, `No proof of the UI change`, `The app could not run for verification`, `Proof could not be attached`, `Changed after verification`.
  - Held actions: `Mark ready`, `Dismiss`, `Retry`.
  - Mark ready's note: `marked ready by you`.
  - Stage record: `Discard skill`.
  - Row words: `risk low`, `risk medium`, `risk high`, `proof ✓`, `no UI change`, `no proof`.
  - PR body headings: `## Proof`, `## Merge risk`.
  - For no UI change: `No UI change: <reason>`.
- **Fixed values:**
  - `verify` `max_rounds: 3` and `effort: high`, on the task's agent (no `agent` key);
  - proof folder `.harness/proof/`;
  - skills folder `.harness/skills/` (`verify/SKILL.md`, `merge-risk/SKILL.md`);
  - kept skill at `~/.openorchestra/factory/repos/<repo key>/verify/SKILL.md`;
  - a draft is saved only when under 64 KB;
  - gotchas: at most 10 per run, each at most 300 characters, exact duplicates skipped;
  - attachments: at most 50 per command;
  - proof extensions: png, jpg, jpeg, gif, webp, mp4, mov, webm.
- **The repo's own skill**, in search order:
  - `.agents/skills/<n>/SKILL.md`, then `.claude/skills/<n>/SKILL.md`, then `skills/<n>/SKILL.md`;
  - with `<n>` tried in the order `verify-ui`, `ui-verification`, `verification`;
  - one found there is used as is, and gotchas are never added to it.
- **Merge-risk skill:** Warp's `merge-risk` SKILL.md, verbatim, with an MIT notice for Warp (warpdotdev/common-skills) and for Matt Pocock (mattpocock/skills) at the top.
- **Commits** end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- **CHANGELOG:** one `### Added` line, in Task 5: `- Factory PRs carry proof from the running app and a merge-risk rating; risky or unproven ones wait for you as drafts.`
- **Subagents never launch the app.** Task 6, the live check, is controller-only.

## Plan rulings on the spec

- **What "changed after verification" compares.** The spec checks "the head is still the verified commit". This plan compares the branch's own change instead: the stable patch-id of `git diff <merge-base with the run's base> HEAD`. The reason is that sync_base's rebase onto a moved base rewrites every commit without changing what the branch does, and comparing commits would re-verify every such run. This keeps the spec's intent ("commits landed after verify") and has two costs:
  - a rebase whose context lines changed near the edit re-verifies anyway;
  - this is conservative, so it never under-verifies.
- **Routing after verify** waits for an app job (the change id and the skill save), the way a foreman stage's result does. The next stage never races that read.

## Review Focus

1. **A clean rebase onto a moved base after verify.** The run must not re-verify, and the PR goes ready (Task 4 test `a_clean_rebase_keeps_the_verification`).
2. **The agent lists a proof path outside `.harness/proof/`** (absolute, `..`, or a symlink that leaves the folder), or a file that isn't an image or video. It's not attached and doesn't count as proof (Task 3 test `proof_outside_the_folder_is_not_proof`).
3. **A workflow saved before this change.** It runs and hands off exactly as today and is never held (Task 4 test `a_workflow_without_verify_is_never_held`).
4. **A held item 1 of a split idea.** Item 2 is released and builds (Task 1 test `a_held_item_releases_the_chain`).
5. **gh uploads only some attachments.** It exits non-zero but prints the URL: the PR is kept, and the failed files count as not attached (Task 3 test `a_partial_upload_keeps_the_pr`).

---

### Task 1: The verify stage, the hold and re-verify in the factory crate

**Files:**
- `crates/factory/src/blueprint.rs` (the key, built-in prompts, validation)
- `crates/factory/src/run.rs`
- `crates/factory/src/edit.rs` (the key round-trips)
- `crates/factory/blueprints/default/blueprint.yaml`
- `crates/factory/blueprints/ready-pr/blueprint.yaml`
- new `crates/factory/blueprints/default/stages/verify.md`
- `crates/factory/blueprints/ready-pr/stages/code_review_fixes.md`

**Produces:**
- **The stage key:** `Stage.verifies: bool` (serde default false, written only when true).
  - Validation: a `verifies` stage must be an agent stage, and a blueprint has at most one.
  - `Blueprint::verify_stage(&self) -> Option<&str>`.
- **`verify` in Request to PR:** `implement → verify → handoff`. It has one route and the Global Constraints values.
- **`verify`'s inputs** (both workflows): `request`, `triage`, `spec`, `plan` and `implement`. In Request to Ready PR it also takes `self_review` and `code_review_fixes`. Each is "when there is one". Both also take `skills: the verification and merge-risk skill paths and the port to use (set by openOrchestra).`
- **`verify` in Request to Ready PR:** `self_review` (passed) `→ verify`. `verify` routes:
  - `broken` → `code_review_fixes`, with `when: The app does not do what the change should.`;
  - everything else → `sync_base`.
  - `code_review_fixes` gains the input `verify: the latest verify outputs, when it found the app broken.`, and its prompt fixes the verify `problems` as well as the review's findings.
- **The verify prompt (`verify.md`).** Its numbered steps follow the spec's "The verify stage" steps 1–6, in order. It also says:
  - never commit or push;
  - put proof only under `.harness/proof/`;
  - stop anything you started;
  - use the merge-risk skill's output format for `risk_report`;
  - never put secrets in proof.
  - Its outputs are the spec's, by name: `ui_change`, `works`, `proof`, `problems`, `risk`, `risk_report`, `gotchas`.
- **`pub struct VerifyOutcome`** with fields:
  - `ui_change: bool`, `ui_reason: String`;
  - `works: Works { Works, Broken, CouldNotRun }`;
  - `proof: Vec<ProofFile { path: String, caption: String }>`;
  - `problems: Vec<(String, Option<String>)>`;
  - `risk: Option<Risk { Low, Medium, High }>`;
  - `risk_report: String`;
  - `gotchas: Vec<String>`.
  - `pub fn verify_outcome(outputs: &BTreeMap<String, Value>) -> VerifyOutcome` reads lists given as JSON or as JSON-in-a-string, like `parse_open_questions`. Anything malformed reads as empty or `None`, never as a panic.
- **`StageAttempt.verified_change: Option<String>`** (serde default): the change id the app recorded when this verify attempt finished.
- **`Run.held: Option<String>`** (serde default): one of the five hold reasons.
- **Hold transitions:**
  - `Run::hold(&mut self, reason: &str, now: &str) -> Step`: the run becomes `Completed` with `held = Some(reason)`. The chain release treats it as completed.
  - `Run::release_hold(&mut self)`: clears `held`, for Mark ready and Dismiss.
  - `Run::retry_held(&mut self, bp: &Blueprint, now: &str) -> Step`: from `Completed` with `held`, clears `held` and begins a new attempt at `verify_stage()`. Otherwise it returns `Park`. `verify`'s round cap is extended the way `retry` does at a cap.
  - `Run::reverify(&mut self, bp: &Blueprint, now: &str) -> Option<Step>`: from the handoff stage, begins a new `verify` attempt. It returns `None` when `verify` is at its `max_rounds`, and then the caller holds `Changed after verification`.

**Tests:**
- `verify_stage_is_in_both_builtins`
- `a_ready_pr_broken_verify_goes_to_fixes_and_back_through_review`
- `verifies_round_trips_and_validates`
- `verify_outcome_reads_lists_and_strings`
- `verify_outcome_ignores_malformed_fields`
- `a_held_run_is_completed_and_keeps_its_reason`
- `a_held_item_releases_the_chain` (Review Focus 4)
- `retry_held_starts_verify_again`
- `reverify_stops_at_three_rounds`
- `old_runs_and_workflows_load_unchanged`

Run `cargo fmt --check`, `cargo test` and `cargo clippy -p factory --all-targets -- -D warnings`.

Commit: `feat(factory): a verify stage, held runs and re-verifying`.

### Task 2: The verification skill store and the verify launch

**Files:**
- new `crates/factory/src/skills.rs`
- new `crates/factory/assets/verify-skill-template.md`
- new `crates/factory/assets/merge-risk/SKILL.md`
- `crates/factory/src/lib.rs`
- `crates/harness-app/src/workspace/factory.rs` (`start_factory_stage`)

**Produces, in `skills.rs`** (pure filesystem functions; every write goes to a temp file, then a rename):
- `pub fn repo_key(main_worktree: &Path) -> String`: a filesystem-safe name from the repo's main worktree path. It's stable, and it differs for two repos with the same folder name.
- `pub fn repo_skill(worktree: &Path) -> Option<PathBuf>`: the repo's own skill, in the Global Constraints order.
- `pub struct KeptSkill { pub path: PathBuf, pub proven: bool }`:
  - `pub fn kept_skill(store: &Path, key: &str) -> Option<KeptSkill>`;
  - `proven` lives in a `meta.json` beside it.
- `pub fn prepare_skills(worktree: &Path, store: &Path, key: &str) -> io::Result<PreparedSkills>`:
  - writes `.harness/skills/verify/SKILL.md` (repo skill, else kept skill, else the template) and `.harness/skills/merge-risk/SKILL.md`;
  - clears `.harness/proof/`;
  - returns `PreparedSkills { source: SkillSource { Repo(PathBuf), Kept, Draft }, verify: PathBuf, merge_risk: PathBuf }`.
- `pub fn save_after_verify(worktree: &Path, store: &Path, key: &str, source: &SkillSource, works: bool, gotchas: &[String]) -> io::Result<SkillChange>`:
  - **Repo:** nothing changes.
  - **Draft, or Kept and not proven, and `works`:** the worktree copy replaces the kept skill when it still has the template's section headings and is under 64 KB. `proven` is set.
  - **Kept and proven:** gotchas are appended under `## Gotchas`, by the Global Constraints rules.
  - It returns `SkillChange { saved: bool, gotchas_added: Vec<String> }`.
- `pub fn discard_skill(store: &Path, key: &str, deleted_dir: &Path) -> io::Result<()>` moves the kept skill and its `meta.json` into `factory/deleted/`.
- **The template** covers the spec's list under "The template", with the section headings `## Start the app`, `## Reach a change`, `## Capture proof` and `## Gotchas`.

**The launch** (`start_factory_stage`), for the blueprint's `verify_stage()` only:
- call `prepare_skills`;
- pick a free port by binding `127.0.0.1:0`, then dropping the listener;
- set the current attempt's input `skills`, before rendering the prompt, to the lines `verification skill: <path> (<a draft: complete it as you learn the app>|<the repo's own; don't change it>|<kept by openOrchestra>)`, `merge-risk skill: <path>` and `port: <n>`;
- keep the `PreparedSkills` on the `LiveRun` for Task 4.
- A `prepare_skills` error fails the stage with `could not prepare the verify skills (<e>)`.

**Tests:**
- `repo_key_is_stable_and_distinct`
- `a_repo_skill_wins_in_search_order`
- `a_first_run_writes_the_template`
- `a_draft_is_kept_only_when_it_worked`
- `an_unproven_kept_skill_is_replaced_by_a_working_run`
- `gotchas_skip_duplicates_long_lines_and_stop_at_ten`
- `a_repo_skill_never_gets_gotchas`
- `discard_moves_the_skill_to_deleted`
- `prepare_clears_old_proof`
- `verify_launch_sets_skills_and_port_inputs`

Run the factory checks and the app checks.

Commit: `feat(factory): a verification skill per repo, handed to the verify stage`.

### Task 3: Proof in the PR

**Files:** `crates/forge/src/{lib,gh}.rs`, `crates/harness-app/src/workspace/factory.rs` (`pr_request`, `push_and_open`, `open_or_find_pr_with`, the `open_pr` job), `crates/harness-app/src/preflight.rs`.

**Produces:**
- **Forge:**
  - `CreatePrRequest.attach: Vec<Attachment { path: PathBuf, alt: String }>`, default empty.
  - `GhCli::create_pr` passes each as `--attach '<path>#<alt>'`, at most 50.
  - A non-zero exit whose stdout holds a PR URL returns that PR with `PrInfo.attach_failed: Vec<PathBuf>`, the files gh reported as failed. If it can't tell which files failed, it lists them all.
  - `fn edit_pr_proof(&self, repo_dir, pr_url, body: &str, attach: &[Attachment]) -> Result<Vec<PathBuf>, ForgeError>` (a default method returns `Err(Unsupported)`) runs `gh pr edit <url> --body-file - --attach …` and returns the failed files.
  - `fn supports_attach(&self) -> bool`: true when `gh pr create --help` lists `--attach`. Read once per `GhCli`.
- **`pub(crate) fn proof_files(cwd: &Path, outcome: &VerifyOutcome) -> (Vec<Attachment>, Vec<String>)`:**
  - The attachable files: the path resolves (after canonicalising) inside `cwd/.harness/proof/`, is a file, and has a proof extension.
  - The rest are returned as `"<path>: <why>"` lines.
- **`pr_request`'s body:**
  - after the body and review notes, `## Proof`: each caption as `- <caption>`, or `No UI change: <reason>`, then `Not attached: <path>` lines for the rest;
  - then `## Merge risk` with `risk_report`, before the footer;
  - `attach` filled from `proof_files`.
- **The `open_pr` job:**
  - with no open PR: create with attachments;
  - with an open PR (re-verify or Retry): `edit_pr_proof` with the rebuilt body.
  - Either way the outputs gain `attached: <count>` and `not_attached: [<paths>]`.
  - When `supports_attach()` is false, nothing is attached (`attached: 0`), and the note says `the GitHub CLI here can't attach proof; update gh`.
- **Preflight:** a Warning check, `GitHub CLI can attach proof to PRs`, failing when `gh pr create --help` lacks `--attach`.

**Tests:**
- `create_passes_attachments`
- `a_partial_upload_keeps_the_pr` (Review Focus 5)
- `edit_replaces_proof_on_an_open_pr`
- `supports_attach_reads_help_once`
- `proof_outside_the_folder_is_not_proof` (Review Focus 2; absolute, `..`, symlink out, wrong extension)
- `pr_body_has_proof_and_merge_risk_sections`
- `no_ui_change_body`
- `an_old_gh_attaches_nothing_and_says_so`
- `preflight_warns_without_attach`

Run the forge checks and the app checks.

Commit: `feat(app): factory PRs carry their proof and merge-risk report`.

### Task 4: After verify, and the hold rule at handoff

**Files:** `crates/harness-app/src/workspace/factory.rs` (the three `apply_result` sites, `deliver_plan`, `factory_deliver`, `finish_factory_job`), `workspace/factory_board.rs` (`group_of`, `morning_summary`).

**Produces:**
- **After a verify Done:**
  - At all three `apply_result` sites, a Done result for `verify_stage()` doesn't go straight to `apply_factory_step`. The app first runs one background job through `linked()`:
    - read the change id: `git diff <merge-base HEAD base> HEAD | git patch-id --stable`, where `base` is `run.base` or `default_base`;
    - call `save_after_verify`.
  - The job then records `verified_change` on that attempt, keeps the `SkillChange` for the record, saves the run, and applies the step. It's guarded by `factory_on_attempts`.
  - A failed read records `None`, which counts as changed at handoff.
- **`pub(crate) fn change_id(runner, cwd: &Path, base: &str) -> Result<String, String>`.**
- **`DeliverPlan` gains:**
  - `Reverify`;
  - `Hold { url: String, reason: &'static str }`.
- **`deliver_plan(run, bp, head, change: Option<&str>)`**, where `change` is the change id read at handoff, the same way. It only applies when `bp.verify_stage()` exists, and runs in this order:
  1. after review-passed, and before the `no_ci_stacked` check, read the latest verify `VerifyOutcome`;
  2. `ui_change`, with `change` not equal to the latest verify attempt's `verified_change`: `Reverify` (Request to Ready PR only);
  3. `risk` High: `Merge risk high`;
  4. a UI change where `works` is `CouldNotRun`: `The app could not run for verification`;
  5. a UI change with no proof: `No proof of the UI change`;
  6. a UI change whose proof didn't reach the PR (the `attached` count in the create_pr outputs, from Task 3, is 0): `Proof could not be attached`.
  - Request to PR's `OpenDraft` is never held.
- **`factory_deliver`:**
  - `Reverify` calls `Run::reverify`. A `None` holds `Changed after verification`.
  - `Hold` calls `Run::hold`, sets a note, sends a notification as for NeedsYou, and saves.
- **Board:**
  - a `Completed` run with `held` is in `Group::NeedsYou`, with its reason as the row line;
  - `morning_summary` counts it under "needs you" when it finished since `last_seen`.

**Tests:**
- `a_clean_rebase_keeps_the_verification` (Review Focus 1)
- `a_ci_fix_after_verify_reverifies`
- `reverify_at_the_cap_holds_changed_after_verification`
- `high_risk_holds`
- `could_not_run_holds_a_ui_change`
- `no_proof_holds_a_ui_change`
- `unattached_proof_holds`
- `no_ui_change_goes_ready_without_proof`
- `a_stacked_item_is_held_before_no_ci_stacked`
- `a_workflow_without_verify_is_never_held` (Review Focus 3)
- `request_to_pr_is_never_held`
- `held_runs_show_under_needs_you_and_in_the_summary`
- `routing_after_verify_waits_for_the_change_id`

Run the app checks.

Commit: `feat(app): the factory holds risky or unproven PRs and re-verifies changed ones`.

### Task 5: What you see

**Files:**
- `workspace/factory_board.rs` (`row_line`, the run header)
- `workspace/ui/factory_list.rs`
- the run record / stage record UI files that show stage outputs today (find them from `factory_list.rs`)
- the task tile's PR badge
- `CHANGELOG.md`

**Produces:**
- **Run rows:**
  - `pub(crate) fn proof_word(run, bp) -> Option<&'static str>` gives `proof ✓`, `no UI change` or `no proof`.
  - `pub(crate) fn risk_word(run, bp) -> Option<&'static str>` gives `risk low` / `risk medium` / `risk high`.
  - A completed run's line is `PR #212 draft · risk low · proof ✓`. A held run's line is its reason, followed by the same words.
  - `risk high` uses the warning colour.
  - A run with no verify outcome shows today's line.
- **Run header:** the same two words beside the PR state.
- **Task tile:** `risk high` beside the PR badge, only when the risk is high.
- **Verify stage record:**
  - each caption with a thumbnail of the image that opens the file (a video shows its caption and opens);
  - the risk report as Markdown;
  - the skill's path with an open link;
  - `Discard skill` (kept skills only), which calls `discard_skill`;
  - the gotchas added (from Task 4's `SkillChange`).
- **Held run actions** (the record and the row's bar): `Mark ready` (runs `mark_ready`, `release_hold`, note `marked ready by you`), `Dismiss` (`release_hold`) and `Retry` (`retry_held`).
  - For an item, Retry is disabled while another run of its chain is building, with the R14 tooltip wording adapted: `A run of this idea is building; Retry once it stops`.
- **The CHANGELOG line.**

**Tests:**
- `row_line_with_risk_and_proof`
- `a_held_row_shows_its_reason`
- `risk_high_only_on_the_tile`
- `mark_ready_releases_the_hold`
- `dismiss_keeps_the_draft`
- `retry_on_a_held_item_waits_for_the_chain`

Run the app checks.

Commit: `feat(app): risk and proof in the Factory view, and actions for held runs`.

### Task 6: Live check (controller-only, with the owner)

In the scratch app (isolated HOME, wrapper exe), on the sandbox repo `omarpr/oo-factory-sandbox`. Nothing is pushed to bible-adventures, the owner's real repo. That makes this a plan-level stand-in for the spec's "bible-adventures" check. First, with the owner's OK, push a small static web page to the sandbox (an `index.html` the skill can serve with `python3 -m http.server $PORT`), so there's a UI to verify:
1. Run a UI request through Request to Ready PR. The first run writes the skill, the PR has captioned screenshots and a merge-risk report, and with risk low or medium it goes ready.
2. Run a docs-only request: `no UI change`, and it goes ready without proof.
3. Get a high rating, by a request that touches auth, or by asking for a risky change. It stays a draft in Needs you, and Mark ready marks it.
4. Make CI fail after verify so ci_fixes commits. Verify runs again before ready.
5. Optionally, run a split idea with a held item 1, and check item 2 builds.

Record the results in the umbrella plan's milestone 5 entry.
