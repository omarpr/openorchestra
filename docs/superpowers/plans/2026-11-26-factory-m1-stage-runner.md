# Factory milestone 1: stage runner — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A request typed into openOrchestra runs through a blueprint's stages (triage → optional spec → implement → handoff), each stage in a fresh agent tab, and ends in a draft PR opened by the app.

**Architecture:** A new headless crate `crates/factory` owns the blueprint format, the run state machine, stage prompt rendering, result reading and run persistence; it has no UI and no clock, so it is unit-tested on every CI platform. `crates/harness-app` gets a `workspace/factory.rs` module that starts runs from the New Task dialog, opens one agent tab per stage, polls each stage's result file, and performs the foreman `handoff` stage itself (push + `Forge::create_pr` with `draft: true`).

**Tech Stack:** Rust 2021, serde + `serde_yaml_ng` 0.10 (already in the app's lockfile), serde_json, tempfile (tests); GPUI in the app.

**Spec:** `docs/plans/2026-11-26-software-factory.md` (milestone 1). Read its Design → Blueprint, Default blueprint, Runs, and Placement sections.

## Global Constraints

- `crates/factory` is headless: no zed, gpui or harness-app dependency; `license = "GPL-3.0-or-later"`; it joins the root workspace `members`.
- No clock and no randomness in `crates/factory`: callers pass ids and ISO-8601 timestamps (same rule as `worktrees`).
- Run state lives in `~/.openorchestra/tasks/<slug>/factory/<run-id>/run.json`. The only thing written in a worktree is the git-excluded stage folder `.harness/factory/<run-id>/<stage>-<attempt>/` (prompt + result file).
- The app opens PRs, always with `draft: true`. Stage agents are told not to push or open PRs.
- A stage that is `worker: foreman` (the blueprint's top-level `worker`) is performed by the app, never by an agent.
- Milestone 1 is single-repo. Multi-repo tasks never get a factory run.
- Factory runs are offered only for agent kinds whose `agent_runtime::fidelity_for` is not `TerminalOnly`.
- Do not run `cargo fmt` in `crates/harness-app` (the crate is not fmt-clean). `crates/factory` must be fmt-clean.
- Build and test `crates/harness-app` from its own directory (`cd crates/harness-app && cargo test`); the root `cargo test` does not include it.
- Every user-visible commit adds one line under `## Unreleased` in `CHANGELOG.md`.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **A half-written result file.** An agent writing `result.json` in several chunks must not be read mid-write: the file is parsed only after two consecutive polls see the same size and mtime (Task 4 test `probe_waits_for_a_stable_file`).
2. **An agent that ignores the contract twice.** The first bad result gets one correction; the second fails the run with the reason, never a loop (Task 2 test `second_bad_result_fails_the_run`).
3. **A blueprint that loops forever** (spec → spec feedback, or a cycle written by a user). A run fails after 20 stage attempts (Task 2 test `runaway_run_fails_after_attempt_cap`).
4. **A prompt file path that escapes the blueprint folder** (`file: ../../.ssh/id_rsa`) is rejected at load (Task 1 test `prompt_file_outside_blueprint_dir_is_rejected`).
5. **The app restarting mid-run.** Active runs are reloaded from `run.json` on launch and their result files are polled again (Task 6 test `active_runs_reload_from_disk`).

---

### Task 1: `factory` crate and blueprint format

**Files:**
- Create: `crates/factory/Cargo.toml`, `crates/factory/src/lib.rs`, `crates/factory/src/blueprint.rs`
- Already present (written by the plan author, do not reword): `crates/factory/blueprints/default/blueprint.yaml`, `crates/factory/blueprints/default/stages/{triage,spec,implement}.md`
- Modify: `Cargo.toml` (root; add `"crates/factory"` to `members`)
- Test: inline `#[cfg(test)] mod tests` in `blueprint.rs`

**Interfaces:**
- Produces:
  - `pub const END: &str = "end";`
  - `pub struct Blueprint { pub name: String, pub worker: String, pub start: String, pub stages: BTreeMap<String, Stage> }`
  - `pub struct Stage { pub name: String, pub worker: String, pub approval: bool, pub inputs: Vec<Field>, pub outputs: Vec<Field>, pub prompt: String, pub to: Vec<Route> }`
  - `pub struct Field { pub name: String, pub description: String }`
  - `pub struct Route { pub stage: String, pub when: Option<String> }`
  - `impl Blueprint { pub fn parse(yaml: &str, load_prompt: &dyn Fn(&str) -> std::io::Result<String>) -> Result<Blueprint, BlueprintError>; pub fn load(path: &Path) -> Result<Blueprint, BlueprintError>; pub fn builtin() -> Blueprint; pub fn stage(&self, name: &str) -> Option<&Stage>; pub fn is_foreman(&self, stage: &Stage) -> bool; pub fn stage_order(&self) -> Vec<&str> }`
  - `pub enum BlueprintError` (thiserror-free; implement `Display` by hand like `worktrees::TaskError`), variants: `Yaml(String)`, `NoStages`, `UnknownStart(String)`, `UnknownTarget { stage: String, target: String }`, `NoRoute(String)`, `BadField { stage: String, line: String }`, `Prompt { stage: String, path: String, error: String }`.

Format rules (the article's blueprint plus `approval`):
- Top level is `blueprint:` with `name` (default `"custom"`), `worker` (default `"foreman"`), `start: { to: <stage> }`, `stages: { <name>: <stage> }`.
- A stage has `worker` (default: the blueprint's `worker`), `approval` (default `false`), `inputs` and `outputs` (optional prose blocks), `prompt` (a string, or `{ file: <path> }` relative to the blueprint file's folder), and `to` (a stage name string, or a list of `{ stage, when }`). Unknown stage keys are an error (`#[serde(deny_unknown_fields)]`) so `aproval: true` is caught.
- Prose fields: each line `name: description` (name matches `[a-z_][a-z0-9_]*`) starts a field; a non-empty line that does not match continues the previous field's description; a non-matching line before any field is `BadField`.
- Every `to` target is a stage name or `END`. A stage with no route is `NoRoute`.
- `load` resolves `file:` paths against the blueprint's folder and rejects any that canonicalize outside it.
- `stage_order` is breadth-first from `start` over `to` targets, in route order, without `END`.

- [ ] **Step 1: Create the crate skeleton and default blueprint files**

`Cargo.toml` dependencies: `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`, `serde_yaml_ng = "0.10"`; dev: `tempfile = "3"`. `Blueprint::builtin()` parses `include_str!("../blueprints/default/blueprint.yaml")` with a loader that maps `stages/triage.md` etc. to `include_str!`s, and panics on error (a test pins that it parses).

- [ ] **Step 2: Write the failing tests**

```rust
#[test]
fn builtin_blueprint_parses_and_matches_the_default_shape() {
    let bp = Blueprint::builtin();
    assert_eq!(bp.start, "triage");
    assert_eq!(bp.stage_order(), vec!["triage", "spec", "implement", "handoff"]);
    let triage = bp.stage("triage").unwrap();
    let targets: Vec<_> = triage.to.iter().map(|r| r.stage.as_str()).collect();
    assert_eq!(targets, vec!["spec", "implement", "handoff"]);
    assert!(bp.stage("spec").unwrap().approval);
    assert!(bp.is_foreman(bp.stage("handoff").unwrap()));
    assert!(!bp.is_foreman(triage));
    let names: Vec<_> = bp.stage("implement").unwrap().outputs.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["summary", "checks", "pr_title", "pr_body"]);
}

#[test]
fn single_string_to_is_one_route_without_condition() { /* `to: handoff` → vec![Route { stage: "handoff", when: None }] */ }

#[test]
fn prose_fields_join_continuation_lines() {
    // "goal: answer or change.\n  more detail\nspec: why" → [goal: "answer or change. more detail", spec: "why"]
}

#[test]
fn unknown_target_is_rejected() { /* to: nowhere → UnknownTarget { stage, target: "nowhere" } */ }

#[test]
fn unknown_start_is_rejected() {}

#[test]
fn misspelled_stage_key_is_rejected() { /* `aproval: true` → Yaml(_) */ }

#[test]
fn prompt_file_outside_blueprint_dir_is_rejected() {
    // tempdir with blueprint.yaml whose stage prompt is { file: "../secret.md" }, and that file existing → Prompt { .. }
}

#[test]
fn load_reads_prompt_files_next_to_the_blueprint() {}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -p factory`
Expected: compile errors / FAIL.

- [ ] **Step 4: Implement `blueprint.rs`**

Deserialize into private `Raw*` structs (`RawPrompt` and `RawTo` as `#[serde(untagged)]` enums), then validate into the public types.

- [ ] **Step 5: Run tests and clippy**

Run: `cargo test -p factory && cargo clippy -p factory -- -D warnings && cargo fmt -p factory -- --check`
Expected: all pass, no warnings.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock crates/factory
git commit -m "feat(factory): add blueprint format and default blueprint"
```

---

### Task 2: Run state machine and stage results

**Files:**
- Create: `crates/factory/src/result.rs`, `crates/factory/src/run.rs`
- Modify: `crates/factory/src/lib.rs` (re-exports)
- Test: inline tests in both files

**Interfaces:**
- Consumes: `Blueprint`, `Stage`, `END` (Task 1).
- Produces:
  - `#[serde(tag = "status", rename_all = "lowercase")] pub enum StageResult { Done { #[serde(default)] next: Option<String>, #[serde(default)] outputs: BTreeMap<String, serde_json::Value> }, Ask { question: String }, Fail { reason: String } }`
  - `pub fn parse_result(text: &str) -> Result<StageResult, String>`
  - `pub fn value_text(v: &serde_json::Value) -> String` (a string as-is; anything else as pretty JSON)
  - `#[serde(tag = "state", rename_all = "snake_case")] pub enum RunState { Running { stage: String }, AwaitingApproval { stage: String }, NeedsYou { stage: String, question: String }, Failed { stage: String, reason: String }, Completed }`
  - `pub struct StageAttempt { pub stage: String, pub attempt: u32, pub started_at: String, pub finished_at: Option<String>, pub inputs: BTreeMap<String, String>, pub result: Option<StageResult>, pub corrections: u32, pub nudges: u32, #[serde(default)] pub tab_id: Option<u64> }` (`tab_id` is set by the app to the agent tab running the attempt; the crate never reads it)
  - `pub struct Run { pub id: String, pub task_id: String, pub request: String, pub blueprint: String, pub created_at: String, pub state: RunState, pub attempts: Vec<StageAttempt>, pub pending_note: Option<String> }` (Serialize + Deserialize)
  - `pub enum Step { Start { stage: String, attempt: u32 }, Foreman { stage: String }, Correct { message: String }, Park, Fail, Finish }`
  - `pub const MAX_ATTEMPTS: usize = 20;`
  - `impl Run`:
    - `pub fn start(id: &str, task_id: &str, request: &str, bp: &Blueprint, now: &str) -> (Run, Step)`
    - `pub fn apply_result(&mut self, bp: &Blueprint, result: StageResult, now: &str) -> Step`
    - `pub fn approve(&mut self, bp: &Blueprint, now: &str) -> Step`
    - `pub fn send_feedback(&mut self, bp: &Blueprint, text: &str, now: &str) -> Step`
    - `pub fn retry(&mut self, bp: &Blueprint, note: Option<&str>, now: &str) -> Step`
    - `pub fn foreman_done(&mut self, bp: &Blueprint, outputs: BTreeMap<String, serde_json::Value>, now: &str) -> Step`
    - `pub fn foreman_failed(&mut self, reason: &str, now: &str) -> Step`
    - `pub fn apply_unreadable(&mut self, error: &str, now: &str) -> Step` — the result file was not valid JSON or not one of the three shapes; same one-correction policy as an invalid `Done` (the correction message includes `error`)
    - `pub fn stalled(&mut self, now: &str) -> Step` — the stage's agent stopped without writing a result after being nudged: `NeedsYou { stage, question: "The <stage> agent stopped without writing its result." }`, `Step::Park`
    - `pub fn current(&self) -> Option<&StageAttempt>`; `pub fn current_mut(&mut self) -> Option<&mut StageAttempt>`
    - `pub fn is_active(&self) -> bool` (Running or AwaitingApproval or NeedsYou)

Behavior:
- Beginning a stage (private `begin`) pushes a `StageAttempt` (attempt = 1 + count of earlier attempts of that stage), fills `inputs`, sets `Running { stage }` and returns `Step::Start`, or `Step::Foreman` when `bp.is_foreman(stage)`. If `attempts.len()` would exceed `MAX_ATTEMPTS`, it sets `Failed { reason: "stopped after 20 stage attempts" }` and returns `Step::Fail`.
- Input values: `request` → `run.request`; a name equal to a stage name → that stage's latest `Done` outputs as `name: value` lines (via `value_text`), or `"(none)"`; `feedback` → `pending_note` (taken) or `"(none)"`; any other name → the outputs of the latest attempt of a *different* stage that has a `Done` result, as lines, or `"(none)"`. If `pending_note` is still set after inputs are filled, store it as input `note` and clear it.
- `apply_result` on the current attempt:
  - `Done`: `next` defaults to the only route when the stage has exactly one. Invalid when `next` is missing with several routes, `next` is not a route target, or a declared output name is missing from `outputs`. On invalid: if `corrections == 0`, increment and return `Correct { message }` naming the problem and the allowed values; otherwise `Failed { reason: "the agent's result was still invalid after a correction: <problem>" }`, `Step::Fail`.
  - Valid `Done`: store result and `finished_at`. If `stage.approval` → `AwaitingApproval`, `Step::Park`. Else route: `END` → `Completed`, `Step::Finish`; otherwise begin the target.
  - `Ask` → store, `NeedsYou { question }`, `Step::Park`. `Fail` → store, `Failed { reason }`, `Step::Fail`.
- `approve` from `AwaitingApproval` routes by the stored `next` exactly as a valid `Done` would. In any other state it returns `Step::Park` and changes nothing.
- `send_feedback` from `AwaitingApproval` sets `pending_note = text` and begins the same stage again.
- `retry` from `NeedsYou` or `Failed` sets `pending_note = note` and begins the same stage again.
- `foreman_done` stores a `Done` result with `outputs` on the current (foreman) attempt and follows its single route.

- [ ] **Step 1: Write the failing tests**

```rust
// helper: fn done(next: &str, outputs: &[(&str, &str)]) -> StageResult
#[test] fn parse_result_reads_the_three_shapes() {}
#[test] fn parse_result_rejects_unknown_status() {}
#[test] fn start_begins_triage_with_the_request_as_input() {
    let bp = Blueprint::builtin();
    let (run, step) = Run::start("r1", "t1", "Add CSV export", &bp, "2026-11-26T10:00:00Z");
    assert_eq!(step, Step::Start { stage: "triage".into(), attempt: 1 });
    assert_eq!(run.current().unwrap().inputs["request"], "Add CSV export");
}
#[test] fn small_change_goes_triage_implement_handoff_end() {
    // triage done(next "implement", all 4 outputs) → Start implement; implement inputs["triage"] contains "goal: change";
    // implement done(no next, 4 outputs) → Foreman { stage: "handoff" }; foreman_done({pr_url}) → Finish, state Completed.
}
#[test] fn spec_stage_parks_for_approval_then_approve_starts_implement() {}
#[test] fn feedback_reruns_spec_with_the_feedback_input() {
    // second spec attempt: attempt == 2, inputs["feedback"] == "Put it in the View menu"
}
#[test] fn next_outside_the_routes_gets_one_correction_naming_the_allowed_stages() {
    // Correct { message } where message contains "spec", "implement" and "handoff"
}
#[test] fn missing_output_gets_a_correction_naming_it() {}
#[test] fn second_bad_result_fails_the_run() {}
#[test] fn ask_parks_and_retry_carries_the_answer_as_a_note() {
    // after retry(Some("Use the View menu")): current().inputs["note"] == "Use the View menu"
}
#[test] fn unreadable_result_gets_one_correction_then_fails() {}
#[test] fn stalled_parks_with_a_question_naming_the_stage() {}
#[test] fn runaway_run_fails_after_attempt_cap() {
    // loop send_feedback on spec until Step::Fail; assert attempts.len() == MAX_ATTEMPTS and state is Failed
}
#[test] fn run_round_trips_through_json() {}
```

- [ ] **Step 2: Run tests to verify they fail** — `cargo test -p factory` → FAIL.

- [ ] **Step 3: Implement `result.rs` and `run.rs`** per the behavior list.

- [ ] **Step 4: Run tests, clippy and fmt check** — same command as Task 1 → pass.

- [ ] **Step 5: Commit** — `git commit -m "feat(factory): add run state machine and stage results"`

---

### Task 3: Stage prompt rendering

**Files:**
- Create: `crates/factory/src/prompt.rs`
- Test: inline

**Interfaces:**
- Consumes: `Blueprint`, `Stage`, `Run`, `StageAttempt` (Tasks 1–2).
- Produces: `pub fn render_stage_prompt(bp: &Blueprint, run: &Run, attempt: &StageAttempt, result_path: &Path) -> String` and `pub fn launch_line(prompt_path: &Path) -> String`.

The rendered prompt is Markdown, in this order:
1. `# openOrchestra factory: <stage> stage` and one line: `Run <run id>, attempt <n>. Work only on this stage; later stages run in fresh sessions.`
2. The stage's prompt text.
3. `## Inputs` — one `### <name>` per declared input with its description in italics and its value from `attempt.inputs`; then `### note` if `attempt.inputs` has `note`.
4. `## When you finish` — exact copy:

```text
When this stage is done, write your result as JSON to:

    <result_path>

Write the file once, when you are finished. openOrchestra reads it to start the next stage. Use one of these shapes:

    {"status": "done", "next": "<stage>", "outputs": {<one key per output below>}}
    {"status": "ask", "question": "<what you need from the requester>"}
    {"status": "fail", "reason": "<why this stage cannot be done>"}

Use "ask" only when you cannot go on without the requester's decision.
```

   followed by `Outputs:` with `- <name>: <description>` per declared output, and, when the stage has more than one route, `Choose "next" from:` with `- <stage>: <when>` per route (`end` routes are listed as `end`). With one route, the line `"next" may be left out.`

`launch_line(prompt_path)` returns exactly: `Read and follow the openOrchestra factory instructions in <prompt_path>.` (the first message the agent receives).

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn triage_prompt_lists_inputs_outputs_routes_and_the_result_path() {
    // contains: "# openOrchestra factory: triage stage", the triage.md first line, "### request", "Add CSV export",
    // "- goal: answer, change, or unclear.", "- spec: A spec is needed", "/wt/.harness/factory/r1/triage-1/result.json"
}
#[test] fn single_route_stage_says_next_may_be_left_out() {}
#[test] fn note_input_is_rendered_when_present() {}
```

- [ ] **Step 2: Run to fail** — `cargo test -p factory prompt` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run tests, clippy, fmt check** → pass.
- [ ] **Step 5: Commit** — `git commit -m "feat(factory): render stage prompts with the result contract"`

---

### Task 4: Run store, stage folders and result probing

**Files:**
- Create: `crates/factory/src/store.rs`
- Test: inline (tempfile)

**Interfaces:**
- Consumes: `Run`, `parse_result`, `StageResult` (Task 2).
- Produces:
  - `pub fn runs_dir(tasks_root: &Path, task_slug: &str) -> PathBuf` → `<tasks_root>/<slug>/factory`
  - `pub fn save_run(runs_dir: &Path, run: &Run) -> io::Result<()>` → atomic write of `<runs_dir>/<run.id>/run.json` (tempfile in the same folder + persist)
  - `pub fn load_runs(runs_dir: &Path) -> Vec<Run>` (skips unreadable/unparsable files; sorted by `created_at`)
  - `pub fn stage_dir(stage_cwd: &Path, run_id: &str, stage: &str, attempt: u32) -> PathBuf` → `<cwd>/.harness/factory/<run_id>/<stage>-<attempt>`
  - `pub fn prepare_stage_dir(dir: &Path, prompt: &str) -> io::Result<(PathBuf, PathBuf)>` → creates the folder, writes `prompt.md`, removes any stale `result.json`, returns `(prompt_path, result_path)`
  - `pub struct ResultProbe { last: Option<(u64, SystemTime)> }` with `pub fn new() -> Self` and `pub fn poll(&mut self, result_path: &Path) -> Option<Result<StageResult, String>>`: `None` while the file is missing or its (len, mtime) differs from the previous poll; once two consecutive polls agree, `Some(parse_result(..))`. After returning `Some`, it resets so a rewritten file is read again.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn save_then_load_round_trips_and_skips_garbage() {}
#[test] fn stage_dir_is_inside_dot_harness() {
    assert_eq!(stage_dir(Path::new("/wt"), "r1", "triage", 1), PathBuf::from("/wt/.harness/factory/r1/triage-1"));
}
#[test] fn prepare_stage_dir_clears_a_stale_result() {}
#[test] fn probe_waits_for_a_stable_file() {
    // poll on a missing file → None
    // write `{"status": "do` (partial) → poll → None (first sighting)
    // overwrite with full `{"status": "done", "next": "implement", "outputs": {}}` → poll → None (size changed)
    // poll again with the file unchanged → Some(Ok(StageResult::Done { .. }))
}
#[test] fn probe_reports_invalid_json_once_stable() {}
```

- [ ] **Step 2–4:** fail, implement, pass (`cargo test -p factory && cargo clippy -p factory -- -D warnings && cargo fmt -p factory -- --check`).
- [ ] **Step 5: Commit** — `git commit -m "feat(factory): persist runs and probe stage results"`

---

## App tasks: facts from the code map

These are the existing app pieces Tasks 5–8 build on (all paths under `crates/harness-app/src/`):

- `workspace/state/tabs.rs`: `open_tab` → `open_tab_with_review(kind, Option<ReviewFollowup>, window, cx)`, which always targets `self.resolve()` (the current selection). `attach_tab` pushes into `self.panes[&r.key]`. `close_tab` and the launch flow (`next_tab_id`, `prepare_agent_launch`, `TerminalPane::new_pending`, `prep.resolve(review)` on a background thread, `term_pane.launch`, `tmux::wait_for_session`).
- `workspace/state.rs`: `resolve()` matches on `self.selection`; `resolve_task(task_id, member_id)`; `AgentLaunchPrep::resolve(self, review: Option<ReviewFollowup>) -> ResolvedLaunch` applies task context, then `continue_args` when `continue_next_agent`, then `prepare_launch`, then `ReviewFollowup::apply` (which appends `["--", prompt]`). A user command override (`prefs.agents[kind].command`) bypasses the structured command.
- `workspace/actions/tasks.rs`: `submit_new_task` and `create_named(name, brief, branch, window, cx)`; a new single-member task opens only a Shell tab.
- `workspace/ui/new_task.rs`: `render_new_task_dialog`; `workspace/ui/dialogs.rs:130` has a checkbox pattern; `NewTaskDialog` is in `workspace.rs:430`.
- `workspace/construct.rs`: periodic loops are `cx.spawn(async move |view, cx| loop { timer; view.update(..) })`; anything that opens a tab needs a window, so use `cx.spawn_in(window, ..)` with `update_in` as the status-bus loop at 572–596 does.
- `tmux.rs`: `session_name(key, tab_id)`, `send_keys_async(session, text)`; inject text must have newlines flattened (see `format_a2a_inject`).
- `workspace/state/alerts.rs`: `agent_tab_state(root, tab_id, kind) -> Option<AgentState>`; `notifier::notify_agent(agent, worktree_name, repo, nav_id, AgentAlert, sound)`; toasts via `set_note` / `set_error_note`.
- `worktrees::GitWorktrees`: `exclude_locally(dir, &[".harness/"])`, `default_remote(worktree)`, `push(worktree, Some((remote, branch)))`.
- `forge::GhCli::new().create_pr(repo_dir, &CreatePrRequest { branch, title, body, base, draft })` returns `PrInfo { number, state, title, url: Option<String> }`; not called by the app today.
- Timestamps: `now_stamp()` in `actions/tasks.rs`; the `time` crate is a dependency.
- Tests in harness-app are inline `#[cfg(test)]` modules on pure functions; there is no helper to build a `HarnessWorkspace`.

Rulings for milestone 1 (from the controller, recorded in the ledger):
- **Every stage runs in the task's worktree.** The spec's "triage in the task folder, worktree created lazily" needs memberless tasks, which do not exist; it moves to milestone 3.
- **Supported agent kinds: Claude Code, Codex and pi**, the kinds whose first user turn is a positional `-- <prompt>` (as `ReviewFollowup` already does), and only when the user has no command override for that kind.
- **Approve and Retry only.** Feedback and answers that need typed text arrive with the Factory view in milestone 2.

### Task 5: Open an agent tab in any pane, with a first message

**Files:**
- Modify: `crates/harness-app/src/workspace/state/tabs.rs`, `crates/harness-app/src/workspace/state.rs`, `crates/harness-app/src/review_overview.rs` (only if `ReviewFollowup::apply` moves)
- Test: inline tests in `state.rs` (next to the existing `AgentLaunchPrep` tests with a fake runtime)

**Interfaces:**
- Produces:
  - `pub(crate) enum FirstTurn { Review(ReviewFollowup), Prompt(String) }` with `pub(crate) fn apply(self, command: &mut AgentCommand)`; `Prompt(p)` appends `["--", p]`.
  - `AgentLaunchPrep::resolve(self, first: Option<FirstTurn>) -> ResolvedLaunch` (replaces the `review` parameter). With any `FirstTurn`, `continue_args` is never applied.
  - `pub(crate) fn resolve_selection(&self, sel: &Selection) -> Option<Resolved>` in `state.rs`; `resolve()` becomes `self.resolve_selection(&self.selection)`.
  - `pub(crate) fn open_agent_tab_at(&mut self, target: Resolved, kind: AgentKind, first_prompt: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Option<u64>` in `tabs.rs`: opens an agent tab in `target.key`'s pane set, returns its tab id, and does not change `self.selection` or focus. If the pane set does not exist yet, it is created the way `ensure_pane` creates that key's set. The tab is never made the pane's active tab (even in the selected pane), unless the pane has no active tab, and focus never moves.
  - `pub(crate) fn has_command_override(&self, kind: &AgentKind) -> bool`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn first_turn_prompt_is_appended_after_a_double_dash() {
    // AgentCommand { args: ["--permission-mode", "auto"] } + FirstTurn::Prompt("Read and follow X.")
    // → args end with ["--", "Read and follow X."]
}
#[test] fn a_first_turn_never_continues_the_last_conversation() {
    // prep with continue_next_agent = true and Some(FirstTurn::Prompt(..)) → no "--continue" / "resume" in args
}
```

- [ ] **Step 2: Run to fail** — `cd crates/harness-app && cargo test first_turn` → FAIL.
- [ ] **Step 3: Implement.** Route `open_tab_with_review`'s agent path through `open_agent_tab_at` so there is one launch path; `open_review_chat` passes `FirstTurn::Review`.
- [ ] **Step 4: Run** — `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → pass (no `cargo fmt`).
- [ ] **Step 5: Commit** — `git commit -m "refactor(app): open agent tabs in any pane with a first message"`

---

### Task 6: Factory controller in the app

**Files:**
- Create: `crates/harness-app/src/workspace/factory.rs` (declare `mod factory;` in `workspace.rs` next to `mod a2a;`)
- Modify: `crates/harness-app/Cargo.toml` (`factory = { path = "../factory" }`), `crates/harness-app/src/workspace.rs` (a `factory: FactoryState` field), `crates/harness-app/src/workspace/construct.rs` (start the tick and reload runs)
- Test: inline tests in `factory.rs`

**Interfaces:**
- Consumes: everything in Tasks 1–4; `open_agent_tab_at`, `resolve_selection`, `has_command_override` (Task 5).
- Produces:
  - `pub(crate) struct FactoryState { pub(crate) blueprint: factory::Blueprint, runs: HashMap<String, LiveRun> }` and `struct LiveRun { run: factory::Run, task_slug: String, cwd: PathBuf, member_key: String, probe: factory::ResultProbe, idle_since: Option<Instant> }`.
  - `pub(crate) fn load_blueprint(data_dir: &Path) -> (factory::Blueprint, Option<String>)`: `<data_dir>/factory/blueprint.yaml` when it exists, else `Blueprint::builtin()`; on a load error, the built-in plus a warning string for `set_error_note`.
  - `pub(crate) fn factory_supported(kind: &AgentKind) -> bool` → true for ClaudeCode, Codex, Pi.
  - `pub(crate) fn new_run_id(stamp: &str) -> String` → `run-` + the stamp's digits (e.g. `run-20261126T101500`); callers pass `now_stamp()`.
  - `pub(crate) fn active_runs(tasks_root: &Path, tasks: &[worktrees::Task]) -> Vec<(String /*slug*/, factory::Run)>` — loads every non-archived single-member task's runs and keeps `is_active()` ones.
  - `pub(crate) enum StallAction { Wait, Nudge, Park }` and `pub(crate) fn stall_action(idle_for: Duration, nudges: u32) -> StallAction`: `Wait` under 45 s; at or past 45 s, `Nudge` when `nudges == 0`, else `Park`.
  - `impl HarnessWorkspace`:
    - `pub(crate) fn start_factory_run(&mut self, task_id: &str, request: &str, window, cx)`
    - `fn factory_tick(&mut self, window, cx)` (every 1 s)
    - `fn apply_factory_step(&mut self, run_id: &str, step: factory::Step, window, cx)`
    - `pub(crate) fn factory_approve(&mut self, task_id: &str, window, cx)` and `pub(crate) fn factory_retry(&mut self, task_id: &str, window, cx)`
    - `pub(crate) fn factory_run_for_task(&self, task_id: &str) -> Option<&factory::Run>` (the newest run of that task)

Behavior:
- `start_factory_run` refuses (with `set_error_note`) when the task has more than one member, its agent kind is not supported, or the kind has a command override. Otherwise it calls `Run::start`, inserts the `LiveRun`, saves, and applies the step.
- `start_factory_run` also refuses when the agent kind's CLI is not on `PATH` (`agent_runtime::resolve_on_path` of the kind's program). Without this check the tab would fall back to a plain shell after its id is returned, the first prompt would be lost, and the run would wait forever.
- Before every `open_agent_tab_at`, resolve the target with `resolve_selection(&Selection::Task { task_id, member_id: Some(worktree_id) })` and check `target.key == a2a_broker::task_member_pane_key(task_id, worktree_id)`; on a mismatch (a stale member resolves to the home member or coordinator) fail the run with `foreman_failed("the task's worktree is gone")` instead of opening a tab elsewhere.
- In `factory_tick`, a running stage whose tab id no longer exists in its pane set (the tab was closed) parks the run with `Run::stalled`.
- Remove the two `#[expect(dead_code)]` attributes Task 5 left on `open_agent_tab_at` and `has_command_override`.
- `Step::Start`: `GitWorktrees::exclude_locally(cwd, &[".harness/"])`; `stage_dir` + `render_stage_prompt` + `prepare_stage_dir`; `open_agent_tab_at(member target, kind, Some(launch_line(prompt_path)))`; store the tab id in `current_mut().tab_id`; reset `probe` and `idle_since`; save.
- `Step::Correct { message }`: delete the stage's `result.json`, then `send_keys_async` to `session_name(member_key, tab_id)` with the message (newlines flattened) followed by ` Write the corrected result to <result_path>.`; save.
- `Step::Park` / `Step::Fail`: save; `set_note` (Park) or `set_error_note` (Fail) naming the task and stage; `notify_agent(.., AgentAlert::NeedsAttention, ..)`.
- `Step::Finish`: save; `notify_agent(.., AgentAlert::Finished, ..)`.
- `Step::Foreman { .. }`: call `run_factory_handoff` (Task 7).
- `factory_tick`, for each `Running` run whose current attempt has a `tab_id`: `probe.poll(result_path)`; `Some(Ok(r))` → `apply_result`; `Some(Err(e))` → `apply_unreadable`. With no result: when `agent_tab_state(cwd, tab_id, kind)` is `Idle`, track `idle_since` and act on `stall_action`: `Nudge` sends `You have not written your openOrchestra factory result yet. When this stage is done, write it to <result_path> as described in <prompt_path>.` and increments `nudges`; `Park` calls `Run::stalled`. Any non-idle state clears `idle_since`.
- On construction, `active_runs` repopulates `runs` so a restart resumes polling.
- Every state change is persisted with `save_run(runs_dir(tasks_root, slug), &run)` before the UI is told.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn only_claude_codex_and_pi_are_supported() {}
#[test] fn run_ids_are_stamp_digits() { assert_eq!(new_run_id("2026-11-26T10:15:00Z"), "run-20261126T101500"); }
#[test] fn stall_waits_then_nudges_once_then_parks() {
    assert!(matches!(stall_action(Duration::from_secs(10), 0), StallAction::Wait));
    assert!(matches!(stall_action(Duration::from_secs(45), 0), StallAction::Nudge));
    assert!(matches!(stall_action(Duration::from_secs(45), 1), StallAction::Park));
}
#[test] fn user_blueprint_overrides_the_builtin_and_a_broken_one_falls_back_with_a_warning() {}
#[test] fn active_runs_reload_from_disk() {
    // tempdir tasks root; one task with a Running run and a Completed run saved via save_run → only the Running one returns
}
```

- [ ] **Step 2: Run to fail** — `cd crates/harness-app && cargo test factory` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → pass.
- [ ] **Step 5: Commit** — `git commit -m "feat(app): run factory stages in agent tabs"`

---

### Task 7: Foreman handoff opens the draft PR

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs`
- Test: inline

**Interfaces:**
- Consumes: `Run::foreman_done`, `Run::foreman_failed` (Task 2); `apply_factory_step` (Task 6).
- Produces:
  - `pub(crate) fn pr_request(run: &factory::Run, branch: &str) -> Option<forge::CreatePrRequest>`: uses the outputs of the last `Done` attempt before the foreman attempt; `Some` only when both `pr_title` and `pr_body` are present and non-empty. `draft: true`, `base: None`, `title` = `pr_title`, `body` = `pr_body` + `"\n\n---\nOpened as a draft by the openOrchestra factory (run <run id>)."`.
  - `fn run_factory_handoff(&mut self, run_id: &str, window, cx)`.

Behavior: with no `pr_request`, call `foreman_done` with no outputs (an answer-only or unclear run ends here; its triage `answer` is shown with `set_note`). Otherwise, on a background thread: `default_remote(cwd)` (none → fail "the repository has no remote to push to"), `push(cwd, Some((remote, branch)))`, then `GhCli::new().create_pr(cwd, &req)`. Success → `foreman_done` with `pr_url` (the `PrInfo.url`, or `#<number>`) and refresh that repo in the forge poller if it is reachable; error → `foreman_failed` with the error text. Then `apply_factory_step` with the returned step.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn pr_request_uses_the_implement_outputs_as_a_draft() {
    // run through triage → implement (pr_title "Add CSV export", pr_body "Adds…") → foreman attempt
    // → Some(req) with draft == true, base == None, title == "Add CSV export", body ends with "(run r1)."
}
#[test] fn answer_only_run_has_no_pr_request() {}
#[test] fn empty_pr_title_has_no_pr_request() {}
```

- [ ] **Step 2–4:** fail, implement, pass (`cd crates/harness-app && cargo test factory && cargo clippy --all-targets -- -D warnings`).
- [ ] **Step 5: Commit** — `git commit -m "feat(app): factory handoff pushes and opens a draft PR"`

---

### Task 8: Start a run from the New Task dialog, and approve or retry it

**Files:**
- Modify: `crates/harness-app/src/workspace.rs` (`NewTaskDialog` gets `factory: bool`), `crates/harness-app/src/workspace/ui/new_task.rs`, `crates/harness-app/src/workspace/actions/tasks.rs`, the center-pane render (`workspace/ui/center.rs`) for the run bar, `CHANGELOG.md`
- Test: inline tests for the pure parts

**Interfaces:**
- Consumes: `start_factory_run`, `factory_run_for_task`, `factory_approve`, `factory_retry`, `factory_supported`, `has_command_override` (Tasks 5–6).
- Produces:
  - `create_named(..) -> Option<String>` returns the new task's id (existing callers ignore it).
  - `pub(crate) fn factory_bar_text(run: &factory::Run) -> Option<(String, FactoryBarAction)>` with `pub(crate) enum FactoryBarAction { None, Approve, Retry }`.

Behavior:
- The dialog shows a `Run as factory` checkbox under the brief, only when exactly one project is selected and the default agent kind is supported without an override. Its label line: `Triage, implement and open a draft PR on its own, in fresh agent tabs.`
- Submitting with the box ticked and an empty brief keeps the dialog open with `A factory run needs a request in the brief.`
- After a successful create, `start_factory_run(task_id, brief)`.
- When the selected task's newest run is not `Completed`, a one-line bar above the tab strip shows `factory_bar_text`:
  - `Running { stage }` → `Factory: <stage> running`, no button
  - `AwaitingApproval { stage }` → `Factory: <stage> is ready for approval` + **Approve**
  - `NeedsYou { stage, question }` → `Factory: <stage> needs you: <question>` + **Retry**
  - `Failed { stage, reason }` → `Factory: <stage> failed: <reason>` + **Retry**
- `CHANGELOG.md` `## Unreleased`: `- Factory runs (preview): tick "Run as factory" in New Task to triage, implement and open a draft PR on their own.`
- Remove the `#[expect(dead_code)]` attributes Task 6 left on `start_factory_run`, `factory_run_for_task`, `factory_approve` and `factory_retry` (they are now called).

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn bar_text_for_each_state() { /* the four states above → exact strings and actions; Completed → None */ }
```

- [ ] **Step 2–4:** fail, implement, pass (`cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings`).
- [ ] **Step 5: Visual check** — done by the controller in Task 9's isolated scratch app (the implementer does not launch the app): the checkbox appears for one project and hides for two; the bar renders in each state.
- [ ] **Step 6: Commit** — `git commit -m "feat(app): start factory runs from New Task"`

---

### Task 9: End-to-end run (controller, with the user)

Not a subagent task. In the isolated scratch app, on a throwaway repo with a GitHub remote the user chooses: run one small request with Claude Code and one with Codex, from triage to a draft PR. Record what each agent did with the contract (corrections, nudges) in the ledger.


---

## Outcome and follow-ups

Four live runs in an isolated scratch app (2026-11-26), none needing a correction or nudge once the agent was logged in:
- **Claude Code**, answer-only request: triage → handoff → end, no PR.
- **Claude Code**, `--region` flag: triage → implement → handoff.
- **Codex**, `--csv` flag: triage → implement → handoff. Codex's sandbox writes `result.json` in the worktree, which settles the spec's open question.
- **Codex**, `--top N` flag: triage → spec → Approve → implement → handoff.

Every handoff stopped at `git push`, because the scratch HOME has no GitHub login. The user accepted that. The push plus draft-PR success path is covered by tests (stub forge), not by a live run.

The final whole-branch review's Important findings I1–I8 were fixed in 9a49350..dc5cfdf. Left for later:

**Before repo blueprints (M3)**
- Validate stage names as `[A-Za-z0-9_-]+` and reject `end`: a `../` stage name escapes the run folder.
- `RawPrompt::File` should `deny_unknown_fields`; untagged-enum errors are opaque; agent stages with no prompt render "".
- The escape test covers only `../`.
- Read `result.json` only if it is a regular file under about 1 MiB (FIFO or symlink to a huge file).

**M2 (Factory view)**
- Label stage tabs by stage, mark finished attempts' tabs, and stop old attempts' tabs holding the WAITING pill.
- Show answer-only answers and PR links in the view, not only in notifications.
- Typed feedback and answers; reload-time stall parks with no note; `now_stamp` epoch seconds need formatting for display.
- Suppress Finished alerts for stage tabs only while the run is active.
- An unexplained selected-tab change in a background pane (active 11 → 12 in run 4).
- Retry after a stall leaves the old agent running next to the new one.
- `factory_run_id_for_task` duplicates `factory_run_for_task`.

**M4 (unattended hardening)**
- Pre-trust worktrees for Claude Code and Codex; detect logged-out agents and usage limits.
- Timeouts on push and `gh`; set-up hooks still running when a run starts.
- Lease: lock-unsupported filesystems show "another instance" text; the instance that loses never retakes the lease; `run.json` is read before the lock is taken.
- After a restart, an agent still on a trust prompt is parked as "exited".
- The liveness wiring before typing has no tests; probe stat/read race; no directory fsync.

**Small**
- Archiving or deleting a task should drop its live run (on Windows, `run.lock` may block the delete).
- A failed `save_run` is only logged; `load_runs` drops unparsable runs silently.
- An adopted non-draft PR is announced as a "draft PR"; the gh warning can replace a just-shown error toast; N13 checks only that `gh` is installed, not that it is signed in.
- PR base comes from the repo default, not `compare_ref`.
- Run pi end to end once, or hide it.
