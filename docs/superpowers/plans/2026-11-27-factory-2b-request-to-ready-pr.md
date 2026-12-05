# Factory milestone 2b: the "Request to Ready PR" workflow — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A second built-in factory workflow, Request to Ready PR (triage → spec → implement → self-review → code-review fixes → create PR → monitor CI → CI fixes → handoff), picked in New Task, with agent, model and effort per stage, the app opening the PR and watching CI mid-run, capped loops, and a PR marked ready when review and CI pass.

**Architecture:** The headless `factory` crate learns the new stage keys (`agent`, `model`, `effort`, `max_rounds`, foreman `does`), routes foreman stages by outcome, enforces per-stage caps with Retry granting one more round, and ships the second built-in blueprint. `forge` gains head-commit checks, failed logs and `pr ready`. The app keeps a list of workflows, launches each stage on its own agent with its flags, and runs three foreman jobs (`deliver`, `open_pr`, `watch_ci`), the CI watch as a pure decision function driven by a 30 s timer.

**Tech Stack:** Rust 2021, serde + `serde_yaml_ng`, serde_json; `gh` CLI through `forge::GhCli`; GPUI in the app.

**Spec:** `docs/superpowers/specs/2026-11-27-factory-2b-request-to-ready-pr-design.md`. Umbrella: `docs/plans/2026-11-26-software-factory.md` → Milestones → 2b. Earlier plans for conventions and interfaces: `docs/superpowers/plans/2026-11-26-factory-m2-factory-view.md`, `docs/superpowers/plans/2026-11-27-factory-view-redesign.md`.

## Global Constraints

- All work on `feat/software-factory`. No new branch, no worktree, no push, no PR.
- `crates/factory` stays headless (no gpui/harness-app dependency), no clock, no randomness; callers pass timestamps. It and `crates/forge` stay `cargo fmt`-clean (`cargo fmt -p factory -p forge`).
- Never run `cargo fmt` in `crates/harness-app`. Build and test it from its own directory: `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings`. The root `cargo test -p factory -p forge` and `cargo clippy -p factory -p forge --all-targets -- -D warnings` cover the two crates.
- Every new field on `Run` or `StageAttempt` is `#[serde(default)]`; every new blueprint key is optional: existing `run.json` files and blueprint files load and behave as today.
- Agents never push; the app pushes and talks to the forge. Nothing a person or agent wrote is typed into a pane; typed lines name only app-built paths.
- Stage-key values fixed by the spec: `agent:` ∈ `claude-code | codex | pi | other`; `does:` ∈ `deliver | open_pr | watch_ci` (absent on a foreman stage = `deliver`); `watch_ci` routes use `when: green` and `when: red`.
- Flag mapping fixed by the spec: Claude Code `--model <m>` / `--effort <e>`; Codex `-c model="<m>"` / `-c model_reasoning_effort="<e>"`; Pi `--model <m>` / `--thinking <e>`.
- Caps fixed by the spec: code_review_fixes `max_rounds: 2`, ci_fixes `max_rounds: 3`; `MAX_ATTEMPTS` 20 counted since the last Retry; CI poll 30 s; "no checks" after 5 min = green; timeout 120 min.
- Copy fixed by the spec: cap reason `"<stage> reached its limit of <N> rounds"`; `"CI still running after 120 min"`; `"CI skipped every check on the draft PR"`; `"the PR was closed"`; refusal `"<stage> needs <Agent>, which isn't installed"`; PR body section heading `Review notes`; the picker label `Workflow`.
- Built-in workflow names: `Request to PR` (unchanged) and `Request to Ready PR`.
- Every user-visible commit adds one line under `## Unreleased` → `### Added` in `CHANGELOG.md` only where the task says so (the factory is unreleased; refinements of unreleased behaviour get no line).
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Subagents never launch the app (the owner's Dev app or the scratch app); the live check is Task 9, controller-only.

## Review Focus

1. **CI results from the commit before the push** (GitHub still shows the old head for a few seconds) are never taken as the outcome: the watch waits until the PR head is the pushed commit (Task 6 test `old_head_results_are_not_trusted`).
2. **An app restart during monitor CI** resumes the watch instead of parking the run as interrupted (Task 7 test `a_watching_run_is_not_interrupted_on_reload`).
3. **A workflow file written before 2b** (no `does`, no agent keys, foreman handoff) loads, round-trips and delivers exactly as today (Task 1 test `a_foreman_stage_without_does_is_deliver`, Task 7 test `deliver_without_an_open_pr_pushes_and_opens_a_draft`).
4. **`agent: other` on a Pi or Codex task** resolves to Codex and Claude Code respectively, and a missing other agent refuses the run before anything is created (Task 4 tests `other_is_codex_unless_the_task_runs_codex`, `a_missing_stage_agent_refuses_the_run`).
5. **A Retry after a stall or launch error** does not widen a loop's cap; only a Retry after the cap itself grants one round (Task 2 test `retry_after_a_stall_does_not_grant_a_round`).

---

### Task 1: New stage keys in the blueprint

**Files:**
- Modify: `crates/factory/src/blueprint.rs`
- Modify: `crates/factory/src/lib.rs` (re-export `ForemanJob`)

**Interfaces:**
- Produces, on `Stage`:
  - `pub agent: Option<String>` — as written (`claude-code`, `codex`, `pi`, `other`); `None` = the task's agent.
  - `pub model: Option<String>`, `pub effort: Option<String>`.
  - `pub max_rounds: Option<u32>`.
  - `pub does: Option<ForemanJob>` — `Some(..)` on every foreman stage (`Deliver` when the file leaves it out), `None` on agent stages.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum ForemanJob { Deliver, OpenPr, WatchCi }` with `pub fn as_str(self) -> &'static str` (`"deliver" | "open_pr" | "watch_ci"`) and `pub fn outcomes(self) -> &'static [&'static str]` (`WatchCi` → `["green", "red"]`, others → `[]`).
- New `BlueprintError::BadStageKey { stage: String, problem: String }`, displayed as `stage "<stage>": <problem>`.
- `RawStage` gains the five optional keys; `to_yaml` writes them when set (`does` only when not `Deliver`, so pre-2b files round-trip byte-stable in meaning) and `parse` reads them back equal.

Validation in `parse` (each a `BadStageKey`):
- `agent` not one of the four values → `unknown agent "<v>"`.
- `does` not one of the three → `unknown job "<v>"`.
- `does` on an agent stage, or `agent`/`model`/`effort`/`max_rounds` on a foreman stage → `"<key>" is not allowed on a <foreman|agent> stage`.
- `watch_ci` whose routes are not exactly one `when: green` and one `when: red` → `watch_ci needs one "green" and one "red" route`.
- `deliver`/`open_pr` with more than one route → `<job> takes one route`.
- `max_rounds: 0` → `max_rounds must be at least 1`.

- [ ] **Step 1: Write the failing tests** (inline in `blueprint.rs`):
  - `a_foreman_stage_without_does_is_deliver`: the built-in `handoff` has `does == Some(ForemanJob::Deliver)`; triage has `does == None`, `agent == None`.
  - `agent_model_effort_and_max_rounds_are_read`: a one-stage file with `agent: codex`, `model: gpt-5`, `effort: high`, `max_rounds: 2` parses to those values.
  - `bad_stage_keys_are_rejected`: one assertion per rule above, matching the `BadStageKey` problem text exactly.
  - `new_keys_round_trip_through_to_yaml`: a blueprint using every key (an agent stage with all four, an `open_pr`, a `watch_ci` with green/red, a `deliver`) parses back equal from `to_yaml`.
  - Keep `builtin_round_trips_through_to_yaml` passing.
- [ ] **Step 2:** `cargo test -p factory blueprint` → the new tests fail (unknown field / missing field).
- [ ] **Step 3: Implement** the fields, the enum, `RawStage` keys and the validation.
- [ ] **Step 4:** `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check` → pass. Then `cd crates/harness-app && cargo test` (the app constructs `Stage` in tests; add the new fields there as `None`).
- [ ] **Step 5: Commit** `feat(factory): agent, model, effort, round caps and app jobs in a workflow's stages` (no CHANGELOG line).

### Task 2: Routing by outcome, round caps and Retry

**Files:**
- Modify: `crates/factory/src/run.rs`

**Interfaces:**
- Consumes: `Stage::{max_rounds, does}`, `ForemanJob::outcomes` (Task 1).
- Produces:
  - `pub fn foreman_done(&mut self, bp: &Blueprint, outcome: Option<&str>, outputs: BTreeMap<String, serde_json::Value>, now: &str) -> Step` — with `Some(o)`, routes to the stage's route whose `when == Some(o)`; with `None`, to the first route (today). An outcome with no matching route fails the run: `"<stage> has no route for outcome <o>"`. Existing callers pass `None`.
  - `Run` gains `#[serde(default)] pub extra_rounds: BTreeMap<String, u32>` and `#[serde(default)] pub attempts_at_retry: usize`.
  - In `begin`: before starting attempt `n` of stage `s` (n = attempts of `s` so far + 1), if `s.max_rounds == Some(cap)` and `n > cap + extra_rounds[s]`, fail with `"<s> reached its limit of <cap + extra> rounds"`. The run-wide check becomes `attempts.len() - attempts_at_retry >= MAX_ATTEMPTS`.
  - In `retry`: set `attempts_at_retry = attempts.len()`; when the run failed because stage `s` is at its cap (the same count check as `begin`, not a string match), increment `extra_rounds[s]` by 1 before `begin`.
  - `pub fn last_outcome(&self, stage: &str) -> Option<String>` — the `outcome` output (string) of the latest Done attempt of `stage`; used by `deliver` (Task 7).

- [ ] **Step 1: Write the failing tests** (inline):
  - `foreman_routes_by_outcome`: a blueprint with `ci: { worker: foreman, does: watch_ci, to: [green→done_stage, red→fix] }`; `foreman_done(.., Some("red"), ..)` starts `fix`; `Some("green")` starts `done_stage`; `Some("blue")` fails with `"ci has no route for outcome blue"`.
  - `foreman_done_without_outcome_takes_the_first_route` (today's handoff).
  - `a_fix_stage_stops_at_its_cap`: with `fix.max_rounds = 2`, the third `begin` of `fix` fails with `"fix reached its limit of 2 rounds"`, state `Failed { stage: "fix" }`.
  - `retry_after_the_cap_grants_exactly_one_round`: after that failure, `retry` starts `fix` attempt 3; when it routes back and a 4th would start, it fails with `"fix reached its limit of 3 rounds"`.
  - `retry_after_a_stall_does_not_grant_a_round` (Review Focus 5): a stalled `fix` attempt 1, `retry` → `extra_rounds` stays empty.
  - `the_run_wide_cap_counts_from_the_last_retry`: 20 attempts then Failed; `retry` starts attempt 21 instead of failing.
  - `old_runs_load_without_the_new_fields`: a `run.json` without `extra_rounds`/`attempts_at_retry` deserializes with defaults.
- [ ] **Step 2:** `cargo test -p factory run` → fail.
- [ ] **Step 3: Implement.** Update the existing `foreman_done` callers in `crates/harness-app` to pass `None` so the app still builds.
- [ ] **Step 4:** factory checks (as Task 1) and `cd crates/harness-app && cargo test`.
- [ ] **Step 5: Commit** `feat(factory): app stages route by outcome, and loops stop at their cap` (no CHANGELOG line).

### Task 3: The Request to Ready PR blueprint

**Files:**
- Create: `crates/factory/blueprints/ready-pr/blueprint.yaml`
- Create: `crates/factory/blueprints/ready-pr/stages/self_review.md`, `code_review_fixes.md`, `ci_fixes.md`
- Modify: `crates/factory/src/blueprint.rs` (`builtins`), `crates/factory/src/review.rs` (findings)

**Interfaces:**
- Produces:
  - `pub fn builtins() -> Vec<Blueprint>` on `Blueprint`: `[Request to PR, Request to Ready PR]`, in that order. `builtin()` stays Request to PR. The ready-pr file's `triage`/`spec`/`implement` prompts load from the default folder's `stages/*.md` (the loader closure maps those paths), so the two workflows share them.
  - `pub fn builtin_named(name: &str) -> Option<Blueprint>`.
  - In `review.rs`: `#[derive(Debug, Clone, PartialEq, Deserialize)] pub struct Finding { pub severity: String, pub file: Option<String>, pub line: Option<u64>, pub problem: String, pub fix: Option<String> }` and `pub fn parse_findings(value: &serde_json::Value) -> Option<Vec<Finding>>` (a list, or a string holding a JSON list, like `parse_open_questions`), and `pub fn nits_section(findings: &[Finding]) -> Option<String>` — `None` with no nits, else `"## Review notes\n\n- <file>:<line>: <problem>"` lines (file/line left out when absent).
- The YAML follows the spec's "Request to Ready PR" block exactly, in the full field form with an `about:` per stage:
  - triage: same routes as Request to PR (spec / implement / handoff).
  - spec: `approval: true`, same as Request to PR.
  - implement: `to: self_review`.
  - self_review: `agent: other`, `effort: high`, inputs `request, triage, spec, implement`, outputs `verdict` ("pass" or "fixes"), `findings` (the JSON list shape from the spec), `notes`; routes `code_review_fixes` ("The review found blocking issues.") and `create_pr` ("The review passed.").
  - code_review_fixes: `max_rounds: 2`, inputs `request, spec, implement, self_review`, outputs `summary, checks`, `to: self_review`.
  - create_pr: `worker: foreman`, `does: open_pr`, `to: monitor_ci`.
  - monitor_ci: `worker: foreman`, `does: watch_ci`, routes `handoff` (green) / `ci_fixes` (red).
  - ci_fixes: `max_rounds: 3`, inputs `request, spec, implement, monitor_ci`, outputs `summary, checks`, `to: monitor_ci`.
  - handoff: `worker: foreman`, `does: deliver`, `to: end`.
- Prompts: `self_review.md` — review the branch against its merge base as a reviewer who did not write it; check the spec's behaviour and Validation, correctness, tests, the repo's instructions files; do not edit files; finding shape and the verdict rule from the spec. `code_review_fixes.md` — fix every blocking finding, nits optional, commit, run the checks, do not push, do not re-review. `ci_fixes.md` — the failing checks and logs are in the `monitor_ci` input; fix them, commit, run what can run locally, do not push.

- [ ] **Step 1: Write the failing tests:**
  - `builtins_are_request_to_pr_then_request_to_ready_pr` (names, order).
  - `ready_pr_has_the_owners_stage_order`: `stage_order()` == `["triage", "spec", "implement", "handoff", "self_review", "code_review_fixes", "create_pr", "monitor_ci", "ci_fixes"]` (breadth-first, as today's rule gives — assert the exact vector the rule yields, and that every spec'd stage is present).
  - `ready_pr_caps_and_agents`: self_review `agent == Some("other")`, `effort == Some("high")`; code_review_fixes `max_rounds == Some(2)`; ci_fixes `max_rounds == Some(3)`; create_pr `does == Some(OpenPr)`; monitor_ci `does == Some(WatchCi)`; handoff `does == Some(Deliver)`.
  - `ready_pr_round_trips_through_to_yaml`.
  - `ready_pr_stages_say_what_they_do`: every stage has an `about`.
  - In `review.rs`: `findings_parse_from_a_list_or_a_string`, `nits_section_lists_only_nits`, `no_nits_no_section`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** factory checks pass.
- [ ] **Step 5: Commit** `feat(factory): the built-in Request to Ready PR workflow` (no CHANGELOG line; Task 4 adds the user-facing one).

### Task 4: Choosing a workflow, and agents checked before a run

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs` (`load_workflows`, `stage_agent`, `workflow_refusal`, `start_factory_run`)
- Modify: `crates/harness-app/src/workspace/ui/new_task.rs` (the picker), the prefs struct (last workflow)
- Modify: `CHANGELOG.md`

**Interfaces:**
- Consumes: `Blueprint::builtins`, `Stage::agent` (Tasks 1, 3).
- Produces:
  - `pub(crate) fn load_workflows(data_dir: &Path) -> (Vec<Blueprint>, Vec<String>)` — the built-ins, then each `<data_dir>/factory/workflows/*/blueprint.yaml` and `<data_dir>/factory/blueprint.yaml` that loads, a user workflow replacing a built-in of the same `name`; the `Vec<String>` holds one warning per file that did not load (today's wording from `load_blueprint`). Replaces `load_blueprint`; `self.factory.blueprint` becomes `self.factory.workflows: Vec<Blueprint>`.
  - `pub(crate) fn stage_agent(stage: &Stage, task_kind: &AgentKind) -> AgentKind` — `None` → `task_kind`; `"other"` → `Codex` unless `task_kind == Codex`, then `ClaudeCode`; else `AgentKind::from(name)`.
  - `pub(crate) fn workflow_refusal(bp: &Blueprint, task_kind: &AgentKind, installed: &dyn Fn(&AgentKind) -> bool, overridden: &dyn Fn(&AgentKind) -> bool) -> Option<String>` — for each agent stage in `stage_order`, the resolved agent must be `factory_supported`, `installed` and not `overridden`; the first that fails gives `"<stage> needs <Agent>, which isn't installed"` / `"<stage> needs <Agent>, which the factory can't run with a custom launch command (Settings → Agents)"` (`<Agent>` = `agent_display`).
  - `start_factory_run(.., workflow: &str, ..)` — snapshots the chosen workflow; refuses with `workflow_refusal`'s note (after the existing task-level checks) and creates nothing.
  - Prefs: `#[serde(default)] factory_workflow: Option<String>`, set on a successful start.
  - New Task, with "Run as factory" ticked: a `Workflow` picker (one row per workflow name, the chosen one ticked — same row style as the project list) above the approval ticks; the ticks come from `approval_rows(<chosen workflow>)`. Starts on `prefs.factory_workflow` if it is still listed, else `Request to PR`.
- CHANGELOG `### Added`: `- The factory has a second workflow, Request to Ready PR: a second agent reviews the change, the app opens the PR and watches CI, and hands it over marked ready for review. Pick it in New Task.`

- [ ] **Step 1: Write the failing tests** (pure, in `factory.rs` tests):
  - `other_is_codex_unless_the_task_runs_codex` (Review Focus 4): Pi → Codex, Claude Code → Codex, Codex → Claude Code; `None` → task kind; `"pi"` → Pi.
  - `a_missing_stage_agent_refuses_the_run`: Request to Ready PR on a Claude task with `installed` false for Codex → `"self_review needs Codex, which isn't installed"`; all installed → `None`.
  - `an_overridden_stage_agent_refuses_the_run`.
  - `user_workflows_join_the_builtins_and_replace_by_name`: temp data dir with `factory/workflows/mine/blueprint.yaml` (name `Mine`) and one named `Request to PR` → list is `[Request to PR (user's), Request to Ready PR, Mine]`; a broken file gives one warning and is left out.
  - `the_picker_starts_on_the_last_workflow_still_listed` — a pure `fn initial_workflow(prefs: Option<&str>, names: &[&str]) -> String`.
- [ ] **Step 2:** `cd crates/harness-app && cargo test factory` → fail. **Step 3:** implement (the dialog's picker last, after the pure parts pass). **Step 4:** `cargo test && cargo clippy --all-targets -- -D warnings`.
- [ ] **Step 5: Commit** `feat(app): pick the factory workflow in New Task` (with the CHANGELOG line).

### Task 5: Each stage on its own agent, model and effort

**Files:**
- Modify: `crates/harness-app/src/workspace/state.rs` (`FirstTurn`), `state/tabs.rs` (open a stage tab), `workspace/factory.rs` (`start_factory_stage`, retitle), `workspace/factory_board.rs` + `ui/factory_graph.rs` + `ui/factory_record.rs` (the stage's agent shown)

**Interfaces:**
- Consumes: `stage_agent` (Task 4), `Stage::{model, effort}`.
- Produces:
  - `pub(crate) fn stage_flags(kind: &AgentKind, model: Option<&str>, effort: Option<&str>) -> Vec<String>` — the spec's table; other kinds → empty.
  - `FirstTurn::Stage { prompt: String, flags: Vec<String> }`: `apply` appends `flags` then `"--", prompt` to the command's args. `start_factory_stage` opens the tab with `stage_agent(..)` as the kind and `FirstTurn::Stage`, titled `stage_tab_title(&agent_short_name(&stage_kind), stage, false)`.
  - Everything that today labels a stage with the task's agent (tab titles and retitling, the graph box icon, the record header, `factory_agent_watch`) uses the stage's agent instead; the record header line adds ` · <model>` and ` · <effort> effort` when set.
- [ ] **Step 1: Write the failing tests:**
  - `stage_flags_per_agent`: Claude `["--model","m","--effort","high"]`; Codex `["-c","model=\"m\"","-c","model_reasoning_effort=\"high\""]`; Pi `["--model","m","--thinking","high"]`; none set → `[]`; OpenCode → `[]`.
  - `a_stage_turn_puts_flags_before_the_prompt` (`FirstTurn::Stage::apply`).
  - `stage_titles_use_the_stage_agent`: Request to Ready PR on a Claude task → self_review's title `"Codex · self_review"`, implement's `"Claude · implement"`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): factory stages run on their own agent, model and effort` (no CHANGELOG line: covered by Task 4's).

### Task 6: Forge calls for the CI watch, and the watch's decision

**Files:**
- Modify: `crates/forge/src/lib.rs`, `crates/forge/src/gh.rs`
- Create: `crates/forge/fixtures/pr_head_checks_*.json` (hand-authored)
- Create: `crates/harness-app/src/workspace/factory_ci.rs` (pure), register in `workspace.rs`

**Interfaces:**
- Produces, in `forge`:
  - `pub struct HeadChecks { pub head: String, pub state: PrState, pub checks: Vec<CheckDetail> }`, `pub struct CheckDetail { pub name: String, pub status: CheckStatus, pub url: Option<String> }`.
  - `Forge::pr_head_checks(&self, repo_dir: &Path, branch: &str) -> Result<Option<HeadChecks>, ForgeError>` — `gh pr view <branch> --json headRefOid,state,isDraft,statusCheckRollup` (the PR found the same way `pr_for_branch` finds it; `None` = no PR). Rollup entries: `CheckRun` (`name`, `status`, `conclusion`, `detailsUrl`) and `StatusContext` (`context`, `state`, `targetUrl`) both map to `CheckDetail` (`SUCCESS`→Pass; `FAILURE|ERROR|TIMED_OUT|CANCELLED|ACTION_REQUIRED|STARTUP_FAILURE`→Fail; `SKIPPED|NEUTRAL`→Skipped; anything still queued/in progress/pending→Running).
  - `Forge::failed_log(&self, repo_dir: &Path, run_id: u64) -> Result<String, ForgeError>` — `gh run view <run_id> --log-failed`.
  - `Forge::mark_ready(&self, repo_dir: &Path, branch: &str) -> Result<(), ForgeError>` — `gh pr ready <branch>` (every value a flag value or after `--`, the arg-injection rule in `gh.rs`).
  - Default trait implementations return `Err(ForgeError::Unavailable)` so other `Forge` impls (test fakes) still compile.
- Produces, in `factory_ci.rs`:
  - `pub(crate) enum CiDecision { Wait, Green { no_ci: bool }, Red, Stop(String) }`.
  - `pub(crate) fn ci_decision(pushed: &str, seen: Option<&HeadChecks>, since_push: Duration) -> CiDecision`: no PR or PR closed/merged → `Stop("the PR was closed")` (since 2026-12-05: merged → `Merged`, which ends the run completed; closed → `Stop("the PR was closed without merging")`; no PR → `Stop("the PR was not found")`); `seen.head != pushed` → `Wait` (until the timeout); no checks and `since_push >= 5 min` → `Green { no_ci: true }`; any `Running` → `Wait`; all finished and every check `Skipped` → `Stop("CI skipped every check on the draft PR")`; any `Fail` → `Red`; else `Green { no_ci: false }`; `since_push >= 120 min` while still waiting → `Stop("CI still running after 120 min")`.
  - `pub(crate) fn actions_run_id(url: &str) -> Option<u64>` — from `https://github.com/<o>/<r>/actions/runs/<id>/…`.
  - `pub(crate) fn tail_lines(text: &str, n: usize) -> String` (n = 200).
- [ ] **Step 1: Write the failing tests:**
  - forge (`crates/forge/tests/gh_parsing.rs`): `head_checks_map_check_runs_and_status_contexts`, `no_pr_is_none_for_head_checks`, `mark_ready_passes_the_branch_as_a_value`, `failed_log_returns_stdout`.
  - `factory_ci.rs`: `old_head_results_are_not_trusted` (Review Focus 1: head ≠ pushed with all-Pass checks → `Wait`), `no_checks_after_five_minutes_is_green`, `no_checks_before_five_minutes_waits`, `only_skipped_checks_stop_the_run`, `passed_and_skipped_is_green`, `any_failure_after_all_finished_is_red`, `running_checks_wait_even_with_a_failure`, `a_closed_pr_stops_the_run`, `two_hours_of_waiting_stops_the_run`, `actions_run_id_reads_the_url`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** `cargo test -p forge`, forge clippy/fmt, app checks.
- [ ] **Step 5: Commit** `feat(forge): head-commit checks, failed logs and marking a PR ready` (no CHANGELOG line).

### Task 7: The app's jobs: deliver, open PR, watch CI

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs` (foreman dispatch, `pr_request`, reload), `factory_ci.rs` (the timer glue stays in `factory.rs`)

**Interfaces:**
- Consumes: `ForemanJob`, `foreman_done(.., outcome, ..)`, `Run::last_outcome` (Tasks 1–2); `HeadChecks`, `failed_log`, `mark_ready`, `ci_decision` (Task 6); `nits_section`, `parse_findings` (Task 3).
- Produces:
  - `Step::Foreman { stage }` dispatches on the stage's `does`: `Deliver` → `run_factory_deliver`, `OpenPr` → `run_factory_open_pr`, `WatchCi` → `run_factory_watch_ci`.
  - `pr_request(run, branch)` reads `pr_title`/`pr_body` from the latest Done attempt that has them (not "the attempt before handoff"), and appends `nits_section` of the latest Done `self_review`'s `findings` before the footer line.
  - `run_factory_open_pr`: push + `open_or_find_pr` off-thread (today's handoff body); success → `foreman_done(bp, None, {"pr_url": url}, now)`; failure → `foreman_failed` with today's error text.
  - `run_factory_deliver`: no PR request (answer-only/unclear) → today's no-PR finish; a PR already open from an earlier `open_pr` attempt → if `last_outcome` of the run's latest `watch_ci` stage is `"green"`, `mark_ready` then finish with `pr_url`; else finish with `pr_url` and the note `"left the PR as a draft: CI did not pass"`; otherwise → today's push + draft PR.
  - `run_factory_watch_ci`: off-thread, push if the remote branch is behind (`git push`, same runner as handoff) and record the pushed commit (`git rev-parse HEAD`) and push time on the live run (`LiveRun::ci_watch: Option<CiWatch { pushed: String, pushed_at: Instant }>`); then every 30 s while the stage is Running, `pr_head_checks` off-thread → `ci_decision`. `Green` → `foreman_done(bp, Some("green"), outputs)`; `Red` → fetch `failed_log` for each failed check with an `actions_run_id`, write `<stage dir>/ci-failures.md` (each check: name, link, `tail_lines(log, 200)`), `foreman_done(bp, Some("red"), outputs)`; `Stop(reason)` → `foreman_failed(reason)`. Outputs: `outcome`, `commit`, `checks` (a JSON list of `{name, status, url}`), and for red `failures` = the `ci-failures.md` text; for no-CI green `note: "no CI checks"`.
  - Reload: a run Running in a `watch_ci` stage is not marked interrupted; after load it re-enters `run_factory_watch_ci` (pushing again is a no-op when the remote is current; `pushed_at` restarts at reload, so the 5-min / 120-min clocks restart — accepted, note it in a comment).
- [ ] **Step 1: Write the failing tests** (pure where possible; extract the job choice and the deliver choice as pure fns):
  - `foreman_jobs_dispatch_by_does` — `fn foreman_job(bp, stage) -> ForemanJob`.
  - `deliver_without_an_open_pr_pushes_and_opens_a_draft` (Review Focus 3) — `fn deliver_plan(run, bp) -> DeliverPlan { NoPr, MarkReady(url), LeaveDraft(url), OpenDraft }`.
  - `deliver_marks_ready_only_after_green`, `deliver_leaves_a_draft_after_red`.
  - `pr_body_gets_review_notes_from_the_last_review`.
  - `pr_request_finds_the_implement_outputs_past_review_stages`.
  - `a_watching_run_is_not_interrupted_on_reload` (Review Focus 2).
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): the factory opens the PR, watches CI and marks the PR ready` (no CHANGELOG line).

### Task 8: The graph and record for nine stages

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_graph.rs`, `ui/factory_record.rs`, `factory_board.rs`

**Interfaces:**
- Consumes: the built-in Request to Ready PR (Task 3).
- Produces:
  - The graph lays Request to Ready PR out with both loops drawn as back edges (code_review_fixes → self_review, ci_fixes → monitor_ci) and the cap shown on the loop's label (`fixes · max 2`); app stages keep the app glyph. Fixed 150×46 boxes, sideways scroll when narrow (M2 rules).
  - The record of a `watch_ci` attempt shows its outcome and each check (name, status, link opening in the browser — `http(s)` only, as `pr_url`), and for red the `ci-failures.md` text; a `self_review` attempt shows its findings as a list (severity, `file:line`, problem, fix) instead of raw JSON.
- [ ] **Step 1: Write the failing tests** (pure helpers in `factory_board.rs`):
  - `loop_labels_carry_the_cap`.
  - `ready_pr_layout_has_two_back_edges` (via `factory::layout`).
  - `check_links_are_http_only`.
  - `findings_render_as_rows` — `fn finding_rows(&Finding) -> (String, String)`.
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): the Factory view shows review findings, CI checks and loop caps` (no CHANGELOG line).

### Task 9: Sandbox CI and the live check (controller-only, with the owner)

**Files:**
- Sandbox repo `omarpr/oo-factory-sandbox`: add `.github/workflows/ci.yml` running `python -m pytest -q` on `pull_request` (a test the request can break). Ask the owner before pushing to the sandbox.
- Modify: `docs/plans/2026-11-26-software-factory.md` (2b outcome), this plan (outcome)

- [ ] **Step 1:** Rebuild the scratch app (isolated `/tmp/oo-lt`, wrapper exe, gh token at launch) and run Request to Ready PR on the sandbox with a request whose first implementation fails a test in CI (e.g. ask for a behaviour change without updating the existing test). Task on Claude Code.
- [ ] **Step 2:** Check: the picker; self_review in a `Codex · self_review` tab with the flags in its command line; a review fix round; `create_pr` opens a draft; `monitor_ci` waits for the pushed commit, goes red, `ci_fixes` gets `ci-failures.md`, goes green; handoff marks the PR ready; the graph shows both loops and the record shows findings and checks.
- [ ] **Step 3:** Record the outcome and follow-ups in the umbrella plan's 2b entry; tear down the scratch app and its tmux server.
- [ ] **Step 4: Commit** `docs(factory): milestone 2b is done; record its live check`.
