# Factory milestone 2: approvals and the Factory view — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Factory entry in the sidebar opens a one-screen view: every factory run grouped by state on the left, the chosen run's workflow graph on the right with the path it took, and a clicked stage's record below it. You can approve, send feedback, answer an agent's question and retry from there. Each run keeps its own blueprint.

**Architecture:** The headless `factory` crate gains a blueprint serializer, per-run approval marks, the answer transitions, a pure graph layout and run-folder helpers (blueprint snapshot, kept prompts), all unit-tested on every CI platform. `crates/harness-app` gives each `LiveRun` its own blueprint, keys factory actions by run id, adds a pure board model (`workspace/factory_board.rs`) and draws the view (`workspace/ui/factory_view.rs`, `workspace/ui/factory_graph.rs`) from a flag over the center, the way Settings is an overlay flag.

**Tech Stack:** Rust 2021, serde + `serde_yaml_ng` 0.10, serde_json, `time` 0.3 (already an app dependency); GPUI (`canvas`, `PathBuilder`) in the app.

**Spec:** `docs/superpowers/specs/2026-11-26-factory-m2-factory-view-design.md`. Umbrella: `docs/plans/2026-11-26-software-factory.md`. M1 plan (conventions, earlier interfaces): `docs/superpowers/plans/2026-11-26-factory-m1-stage-runner.md`. Mockup the owner picked (layout A): `.superpowers/brainstorm/98026-1795740231/content/factory-layout.html`.

## Global Constraints

- All work on `feat/software-factory`. No new branch, no worktree, no push, no PR.
- `crates/factory` stays headless (no gpui/zed/harness-app dependency), with no clock and no randomness: callers pass timestamps (epoch-seconds strings from `now_stamp`). It must stay `cargo fmt`-clean.
- Do not run `cargo fmt` in `crates/harness-app`.
- Build and test `crates/harness-app` from its own directory: `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings`. The root `cargo test` / `cargo clippy --all-targets -- -D warnings` cover `crates/factory`.
- Every new field on `Run` or `StageAttempt` is `#[serde(default)]`: M1 `run.json` files must still load.
- Nothing a person or agent wrote is ever typed into a pane. Typed lines name only app-built paths (M1's `correction_line` rule).
- Run folder layout: `~/.openorchestra/tasks/<slug>/factory/<run_id>/` holds `run.json`, `run.lock`, and now `blueprint.yaml` and `<stage>-<attempt>/prompt.md`. The worktree's `.harness/factory/<run_id>/<stage>-<attempt>/` keeps `prompt.md`, `result.json`, `correction.md` and now `answer.md`.
- Copy fixed by the spec: "Ask me before moving on" (start dialog tick); "No factory runs yet" / "Start a factory run" (empty state); "replaced by a later run"; "prompt not kept"; "tab closed"; "workflow saved when this run was reloaded"; "(another openOrchestra instance is running it)"; "answered, no change"; "Open in Factory"; "Open task"; "Send feedback"; "Send answer"; "Approve"; "Retry"; "Answer"; stage tab title `<agent tab label> · <stage>` (the short name an ordinary agent tab shows, e.g. `Claude · triage`), a finished attempt's tab prefixed `✓ `.
- Every user-visible commit adds one line under `## Unreleased` in `CHANGELOG.md`.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **An answer full of shell syntax or newlines** (`$(rm -rf ~)`, backticks, three paragraphs) never reaches the terminal: only the fixed line naming `answer.md` and `result.json` is typed (Task 6 test `an_answer_types_only_app_built_paths`).
2. **A half-written or unparsable `run.json`** met by the 5 s refresh is skipped without dropping the task's other runs or the rest of the board (Task 7 test `board_skips_an_unreadable_run_and_keeps_the_rest`).
3. **A multi-line question or failure reason** shows as one truncated line in a list row and the run bar, never breaking the row's layout (Task 7 test `row_line_is_one_line`).
4. **A run another instance drives, or one a later run replaced,** offers no buttons in the list or the stage record (Task 7 test `row_action_needs_the_lease_and_the_newest_run`).
5. **A run that started yesterday** shows its date, not only a time that reads as today (Task 7 test `display_stamp_adds_the_date_when_not_today`).

---

### Task 1: Blueprint serializer and stage-name check

**Files:**
- Modify: `crates/factory/src/blueprint.rs`
- Test: inline tests in `blueprint.rs`

**Interfaces:**
- Produces:
  - `impl Blueprint { pub fn to_yaml(&self) -> String }`: a complete file that `Blueprint::parse(&yaml, &|_| Err(..))` reads back to an equal `Blueprint`. Every prompt is written inline as text, never `{ file: }`. Every stage writes `worker` and `approval` explicitly; `to` is always the list form `- { stage, when }` (omit `when` when `None`); `inputs`/`outputs` are written as `name: description` lines.
  - New `BlueprintError::BadStageName(String)`; `parse` rejects a stage name that does not match `[A-Za-z0-9_-]+`, or is `end` (the M1 follow-up: a `../` stage name would escape the run folder, and Task 4 now writes stage names into the data dir).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn builtin_round_trips_through_to_yaml() {
    let bp = Blueprint::builtin();
    let back = Blueprint::parse(&bp.to_yaml(), &|p| Err(std::io::Error::other(format!("no file {p}")))).unwrap();
    assert_eq!(back, bp);
}

#[test]
fn file_prompts_are_inlined_by_to_yaml() {
    // write a user blueprint with `prompt: { file: stages/build.md }` to a temp dir,
    // Blueprint::load it, then:
    let yaml = bp.to_yaml();
    assert!(!yaml.contains("file:"));
    assert_eq!(Blueprint::parse(&yaml, &|_| unreachable!()).unwrap(), bp);
}

#[test]
fn stage_names_must_be_plain() {
    for bad in ["../x", "a b", "end", ""] {
        // a one-stage blueprint named `bad`
        assert!(matches!(parse_one_stage(bad), Err(BlueprintError::BadStageName(_))), "{bad}");
    }
    assert!(parse_one_stage("build-2_x").is_ok());
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p factory blueprint`
Expected: FAIL (no `to_yaml`, no `BadStageName`).

- [ ] **Step 3: Implement `to_yaml` and the name check in `blueprint.rs`**

Serialize through a `Serialize`-deriving mirror of the raw structs (or add `Serialize` to `RawFile`/`RawBlueprint`/`RawStage`/`RawRoute` with `skip_serializing_if = "Option::is_none"`), via `serde_yaml_ng::to_string`. Field descriptions round-trip because `parse_fields` joins continuation lines with one space; write each field on one line.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check`
Expected: PASS.

- [ ] **Step 5: Commit** (`feat(factory): write a blueprint back out as one self-contained file`; no CHANGELOG line, nothing user-visible yet)

---

### Task 2: Per-run approval marks and answering a question

**Files:**
- Modify: `crates/factory/src/run.rs`, `crates/factory/src/lib.rs` (re-export `Exchange`)
- Modify (callers of `Run::start`): `crates/harness-app/src/workspace/factory.rs`
- Test: inline tests in `run.rs`

**Interfaces:**
- Produces:
  - `Run.approvals: BTreeMap<String, bool>` (`#[serde(default)]`).
  - `pub fn start(id: &str, task_id: &str, request: &str, bp: &Blueprint, approvals: BTreeMap<String, bool>, now: &str) -> (Run, Step)` (new `approvals` parameter).
  - `pub fn needs_approval(&self, stage: &Stage) -> bool`: the run's mark for `stage.name`, else `stage.approval`. `apply_result` uses it instead of `stage.approval`.
  - `pub struct Exchange { pub question: String, pub answer: String, pub asked_at: String, pub answered_at: String }` (Serialize, Deserialize, Debug, Clone, PartialEq).
  - `StageAttempt.exchanges: Vec<Exchange>` (`#[serde(default)]`).
  - `Step::Answer { text: String }`: type the answer into the running agent.
  - `pub fn is_asking(&self) -> bool`: `NeedsYou` and the current attempt's result is `Ask` (the counterpart of `is_stalled`).
  - `pub fn answer(&mut self, text: &str, now: &str) -> Step`: only when `is_asking()`. Pushes `Exchange { question, answer: text, asked_at: <attempt.finished_at, or "" if none>, answered_at: now }`, clears the attempt's `result` and `finished_at`, sets `Running { stage }` on the same attempt, returns `Step::Answer { text }`. Otherwise `Step::Park`, changing nothing.
  - `pub fn answer_fresh(&mut self, bp: &Blueprint, text: &str, now: &str) -> Step`: valid when `is_asking()`, or when `Running` on an attempt with `result == None` whose `exchanges.last()` exists (the state `answer` left). Marks that attempt finished at `now` (result stays `None`), then begins a new attempt of the same stage with `pending_note = "You asked: <question>\nThe answer: <text>"`. Otherwise `Step::Park`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_run_mark_overrides_the_blueprint_approval() {
    let bp = Blueprint::builtin();
    let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::from([("spec".into(), false)]), T);
    run.apply_result(&bp, triage("spec"), T);
    let step = run.apply_result(&bp, spec_done(), T);
    assert_eq!(step, Step::Start { stage: "implement".into(), attempt: 1 });
}

#[test]
fn an_unlisted_stage_uses_the_blueprint_mark() {
    let bp = Blueprint::builtin();
    let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
    run.apply_result(&bp, triage("spec"), T);
    assert_eq!(run.apply_result(&bp, spec_done(), T), Step::Park);
    assert!(matches!(run.state, RunState::AwaitingApproval { .. }));
}

#[test]
fn answer_resumes_the_same_attempt_and_records_the_exchange() {
    // start, apply Ask { question: "Which menu?" } at T, answer("Use View", T2)
    assert_eq!(step, Step::Answer { text: "Use View".into() });
    assert_eq!(run.state, RunState::Running { stage: "triage".into() });
    assert_eq!(run.attempts.len(), 1);
    let a = run.current().unwrap();
    assert_eq!(a.result, None);
    assert_eq!(a.exchanges, vec![Exchange { question: "Which menu?".into(), answer: "Use View".into(), asked_at: T.into(), answered_at: T2.into() }]);
    // a later Done result on that attempt routes as usual
}

#[test]
fn answer_is_refused_for_a_stall_and_for_a_running_stage() {
    // stalled(StallCause::Exited) → answer(...) == Step::Park, state unchanged
    // Running → answer(...) == Step::Park
}

#[test]
fn answer_fresh_starts_a_new_attempt_with_the_exchange_as_its_note() {
    // from is_asking(): Start { stage: "triage", attempt: 2 }, note == "You asked: Which menu?\nThe answer: Use View"
    // and from the Running state answer() left: same, and attempt 1 has finished_at Some, result None
}

#[test]
fn m1_run_json_without_new_fields_loads() {
    // an M1-shaped run.json literal without `approvals` and `exchanges`
    let run: Run = serde_json::from_str(M1_JSON).unwrap();
    assert!(run.approvals.is_empty() && run.attempts[0].exchanges.is_empty());
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p factory run`
Expected: FAIL to compile (new signature, new items).

- [ ] **Step 3: Implement in `run.rs`**; update every `Run::start` call (tests here, `start_factory_run` in the app passes `BTreeMap::new()` until Task 10).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check`, then `cd crates/harness-app && cargo test factory`
Expected: PASS.

- [ ] **Step 5: Commit** (`feat(factory): per-run approval marks, and answering an agent's question`)

---

### Task 3: Graph layout

**Files:**
- Create: `crates/factory/src/layout.rs`; Modify: `crates/factory/src/lib.rs` (`pub mod layout;` and re-exports)
- Test: inline tests in `layout.rs`

**Interfaces:**
- Produces:
  - `pub enum Rerun { Feedback, Retry }`
  - `pub enum EdgeKind { Forward, Back, SelfLoop }`
  - `pub struct NodePos { pub stage: String, pub column: usize, pub row: usize }`
  - `pub struct Edge { pub from: String, pub to: String, pub kind: EdgeKind, pub when: Option<String>, pub rerun: Option<Rerun> }`
  - `pub struct Layout { pub nodes: Vec<NodePos>, pub edges: Vec<Edge>, pub columns: usize, pub rows: usize }` (all `Debug, Clone, PartialEq`)
  - `pub fn layout(bp: &Blueprint, reruns: &[(String, Rerun)]) -> Layout`
  - `pub fn reruns_for(bp: &Blueprint, run: Option<&Run>) -> Vec<(String, Rerun)>`: `Feedback` for every stage whose approval is on (the run's mark when `run` is given, via `needs_approval`), and with a run, `Retry` for every other stage the run attempted more than once. One entry per stage.
  - `impl Run { pub fn path(&self) -> Vec<(String, String)> }` (in `run.rs`): the stage of each attempt paired with the next attempt's stage, in order; a rerun is a pair with the same stage.

Algorithm (the spec's, restated so the tests pin it):
- Back edges: depth-first from `bp.start`, following `to` in route order; a route to a stage on the current DFS stack is `Back`; a route to itself is `SelfLoop` (with `rerun: None`). `END` targets are dropped.
- Columns: longest-path layering over `Forward` edges only (start = column 0). Stages unreachable from the start go in one extra last column.
- Rows: within a column, the order stages were first visited by the DFS (unreachable ones by name).
- Each `(stage, rerun)` in `reruns` adds a `SelfLoop` edge `stage → stage` with `rerun: Some(..)`, unless the blueprint already routes that stage to itself.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn default_blueprint_lays_out_left_to_right() {
    let l = layout(&Blueprint::builtin(), &[]);
    assert_eq!(col_row(&l), vec![("triage", 0, 0), ("spec", 1, 0), ("implement", 2, 0), ("handoff", 3, 0)]);
    assert!(l.edges.iter().all(|e| e.kind == EdgeKind::Forward));
    assert_eq!(l.edges.len(), 5); // triage→spec, triage→implement, triage→handoff, spec→implement, implement→handoff
    assert_eq!((l.columns, l.rows), (4, 1));
}

#[test]
fn a_cycle_becomes_one_back_edge() { /* a → b → c → a: c→a is Back; columns a0 b1 c2 */ }

#[test]
fn a_self_route_is_a_self_loop() { /* a → [a, end] */ }

#[test]
fn an_unreachable_stage_goes_last() { /* start a → end; stray b → end: b in column 1 */ }

#[test]
fn one_stage() { /* a → end: one node (a,0,0), no edges */ }

#[test]
fn reruns_add_labelled_self_loops() {
    let bp = Blueprint::builtin();
    assert_eq!(reruns_for(&bp, None), vec![("spec".to_string(), Rerun::Feedback)]);
    // a run with two triage attempts: [("spec", Feedback), ("triage", Retry)] (order: blueprint stage_order)
    let l = layout(&bp, &reruns_for(&bp, None));
    assert!(l.edges.iter().any(|e| e.from == "spec" && e.to == "spec" && e.kind == EdgeKind::SelfLoop && e.rerun == Some(Rerun::Feedback)));
}

#[test]
fn path_pairs_consecutive_attempts() {
    // triage, spec, spec (feedback), implement → [(triage,spec),(spec,spec),(spec,implement)]
}
```

- [ ] **Step 2: Run them to see them fail** — `cargo test -p factory layout` → FAIL (no module).

- [ ] **Step 3: Implement `layout.rs` and `Run::path`.**

- [ ] **Step 4: Run** `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check` → PASS.

- [ ] **Step 5: Commit** (`feat(factory): lay out a blueprint's stages as a left-to-right graph`)

---

### Task 4: Run-folder blueprint snapshot and kept prompts

**Files:**
- Modify: `crates/factory/src/store.rs`, `crates/factory/src/lib.rs`
- Test: inline tests in `store.rs`

**Interfaces:**
- Produces:
  - `pub fn save_blueprint_snapshot(runs_dir: &Path, run_id: &str, bp: &Blueprint) -> io::Result<()>`: atomically writes `bp.to_yaml()` to `<runs_dir>/<run_id>/blueprint.yaml` (same temp-file-and-persist pattern as `save_run`).
  - `pub fn load_blueprint_snapshot(runs_dir: &Path, run_id: &str) -> Result<Option<Blueprint>, BlueprintError>`: `Ok(None)` when the file is missing; parses with a `load_prompt` that always errors, so a snapshot with a `file:` prompt is an error.
  - `pub fn kept_prompt_path(runs_dir: &Path, run_id: &str, stage: &str, attempt: u32) -> PathBuf`: `<runs_dir>/<run_id>/<stage>-<attempt>/prompt.md`.
  - `pub fn keep_prompt(runs_dir: &Path, run_id: &str, stage: &str, attempt: u32, prompt: &str) -> io::Result<PathBuf>`: creates the folder and writes the file.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn snapshot_round_trips_and_a_missing_one_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_blueprint_snapshot(dir.path(), "run-1").unwrap(), None);
    save_blueprint_snapshot(dir.path(), "run-1", &Blueprint::builtin()).unwrap();
    assert_eq!(load_blueprint_snapshot(dir.path(), "run-1").unwrap(), Some(Blueprint::builtin()));
}

#[test]
fn a_broken_snapshot_is_an_error() { /* write "blueprint: [x" → Err(_) */ }

#[test]
fn kept_prompts_sit_next_to_run_json_and_do_not_confuse_load_runs() {
    // save_run(run-1), keep_prompt(run-1, "triage", 1, "hi"); load_runs(dir) still returns exactly that run,
    // and read_to_string(kept_prompt_path(..)) == "hi"
}
```

- [ ] **Step 2: Run them to see them fail** — `cargo test -p factory store` → FAIL.
- [ ] **Step 3: Implement in `store.rs`.**
- [ ] **Step 4: Run** `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check` → PASS.
- [ ] **Step 5: Commit** (`feat(factory): keep each run's blueprint and stage prompts in its run folder`)

---

### Task 5: Each run follows its own blueprint; actions keyed by run

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs`, `crates/harness-app/src/workspace/ui/center.rs` (run bar calls)
- Test: inline tests in `factory.rs`

**Interfaces:**
- Consumes: Task 1 `to_yaml`, Task 2 `Run::start(.., approvals, now)`, Task 4 snapshot/prompt helpers.
- Produces:
  - `LiveRun.blueprint: Blueprint`. Every state-machine and prompt call for a run (`apply_result`, `approve`, `send_feedback`, `retry`, `answer`, `answer_fresh`, `foreman_done`, `foreman_failed`, `render_stage_prompt`, `pr_request`/`handoff_request` lookups) uses `live.blueprint`, never `self.factory.blueprint`. `self.factory.blueprint` is used only by `start_factory_run` and the start dialog.
  - `start_factory_run(&mut self, task_id: &str, request: &str, approvals: BTreeMap<String, bool>, window, cx)`: saves the snapshot before the first stage starts; if that save fails, the run is refused with an error note naming the error (no run is created).
  - `Run.snapshot_late: bool` (`#[serde(default)]`, in the `factory` crate): the snapshot was written on reload, not at start.
  - `FactoryState::load`: a resumed run loads its snapshot. Missing → write one from the current blueprint, set `snapshot_late = true` and save the run. Whenever `snapshot_late` is true the graph header shows "workflow saved when this run was reloaded". Broken → the run is failed with reason `the run's saved workflow could not be read (<error>)` and saved.
  - `start_factory_stage` also calls `::factory::keep_prompt` with the rendered prompt; a failure only logs a warning.
  - Run-keyed actions, replacing the task-keyed ones: `pub(crate) fn factory_approve(&mut self, run_id: &str, window, cx)`, `factory_retry(run_id, ..)`, `factory_send_feedback(&mut self, run_id: &str, text: &str, window, cx)`, `factory_answer(&mut self, run_id: &str, text: &str, window, cx)` (Task 6 fills its body; here it may call `answer_fresh` only). `pub(crate) fn factory_newest_run_id(&self, task_id: &str) -> Option<String>`; `factory_run_id_for_task` is deleted and `factory_run_for_task` uses `factory_newest_run_id`.
  - `pub(crate) fn factory_load_run(&mut self, run_id: &str, task_id: &str) -> bool`: if the run is not in `self.factory.runs`, read it (and its snapshot) from disk, take its lease, and insert it as a `LiveRun` the same way `FactoryState::load` does; `false` when it is missing, its lease is held elsewhere, or another run of the task is active. Each action calls it first.
  - The run bar passes `factory_newest_run_id(task)`.

- [ ] **Step 1: Write the failing tests** (pure pieces; factor what the tests need out of `FactoryState::load` into `fn run_blueprint(runs_dir: &Path, run: &mut Run, current: &Blueprint) -> Result<(Blueprint, Option<String>), String>`)

```rust
#[test]
fn a_run_keeps_its_snapshot_after_the_user_blueprint_changes() {
    // save a snapshot of builtin for run-1; current = a one-stage user blueprint
    let (bp, note) = run_blueprint(&dir, &mut run, &user_bp).unwrap();
    assert_eq!(bp, Blueprint::builtin()); assert_eq!(note, None);
}

#[test]
fn an_m1_run_gets_a_snapshot_on_first_load_and_a_note() {
    let (bp, note) = run_blueprint(&dir, &mut run, &Blueprint::builtin()).unwrap();
    assert_eq!(note.as_deref(), Some("workflow saved when this run was reloaded"));
    assert!(run.snapshot_late);
    assert!(::factory::load_blueprint_snapshot(&dir, &run.id).unwrap().is_some());
    // second call: same note, no rewrite needed
}

#[test]
fn a_broken_snapshot_fails_the_run() { /* Err(reason) starts with "the run's saved workflow could not be read" */ }
```

- [ ] **Step 2: Run to see them fail** — `cd crates/harness-app && cargo test factory` → FAIL.
- [ ] **Step 3: Implement**, moving every call site to `live.blueprint` (grep `self.factory.blueprint` until only the start path remains).
- [ ] **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG line under Unreleased → Changed: "A factory run now keeps the workflow it started with, even if you edit your blueprint while it runs." (`feat(app): run each factory run on its own saved workflow`)

---

### Task 6: Answers into the running agent; Retry stops the old agent

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs`, `crates/harness-app/src/workspace/state/tabs.rs` (only if a close-by-pane-key helper is missing)
- Test: inline tests in `factory.rs`

**Interfaces:**
- Consumes: Task 2 `answer`, `answer_fresh`, `Step::Answer`, `is_asking`; Task 5 run-keyed actions.
- Produces:
  - `fn answer_line(answer_path: &Path, result_path: &Path) -> String`, exactly: `Your question was answered. Read <answer_path>, then carry on and write your result to <result_path>.`
  - `factory_answer(run_id, text, ..)`: calls `live.run.answer(text, now)`, saves, and `apply_factory_step` handles `Step::Answer { text }` in `fn answer_factory_stage(&mut self, run_id: &str, text: &str, cx)`: remove `result.json` (ignore NotFound), reset `probe` and `idle_since`, write `answer.md` next to it with the text, save, then type `answer_line(..)` through `type_into_stage`.
  - `LiveRun.typing_answer: Option<String>`: set to the answer text before typing, cleared once typing is confirmed. When `factory_agent_gone` runs with it set, it calls `answer_fresh(&live.blueprint, &text, now)` instead of `stalled(..)`, and, when `alive` was `None` (could not tell), first closes the old attempt's tab.
  - `pub(crate) fn close_tab_in(&mut self, key: &str, tab_id: u64, window, cx)` if no helper exists that closes a tab in a pane other than the selected one (`close_tab` uses `self.resolve()`).
  - Whenever a new attempt of a stage starts (Retry after a stall or failure, Send feedback, `answer_fresh`), the previous attempt's tab, if still open, is closed after the run is saved and before the new attempt's tab opens.
  - A stall found by `FactoryState::load` (the `Interrupted` path) now raises the same note and alert as a live stall (`factory_parked`) once the workspace is built.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn an_answer_types_only_app_built_paths() {
    let line = answer_line(Path::new("/w/.harness/factory/r/triage-1/answer.md"), Path::new("/w/.harness/factory/r/triage-1/result.json"));
    assert_eq!(line, "Your question was answered. Read /w/.harness/factory/r/triage-1/answer.md, then carry on and write your result to /w/.harness/factory/r/triage-1/result.json.");
    assert!(!line.contains('\n'));
    // and the text written to answer.md for an answer "$(rm -rf ~)\n`x`" is byte-for-byte that text
}
```

Plus a test of the decision `factory_agent_gone` makes, factored as `fn gone_step(typing_answer: Option<&str>, alive: Option<bool>) -> GoneAction` with `enum GoneAction { Stall(StallCause), AnswerFresh { close_tab: bool } }`:

```rust
#[test]
fn a_lost_answer_goes_to_a_fresh_attempt() {
    assert_eq!(gone_step(None, Some(false)), GoneAction::Stall(StallCause::Exited));
    assert_eq!(gone_step(None, None), GoneAction::Stall(StallCause::Unreachable));
    assert_eq!(gone_step(Some("x"), Some(false)), GoneAction::AnswerFresh { close_tab: false });
    assert_eq!(gone_step(Some("x"), None), GoneAction::AnswerFresh { close_tab: true });
}
```

- [ ] **Step 2: Run to see them fail** — `cd crates/harness-app && cargo test factory` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG lines: Added "Answer a factory agent's question and it carries on in the same session."; Fixed "Retrying a factory stage no longer leaves the old agent running beside the new one." (`feat(app): answer a factory agent in place, and stop the old agent on retry`)

---

### Task 7: Board model (pure)

**Files:**
- Create: `crates/harness-app/src/workspace/factory_board.rs`; Modify: `crates/harness-app/src/workspace.rs` (`mod factory_board;`)
- Test: inline tests in `factory_board.rs`

**Interfaces:**
- Consumes: `::factory::{Run, RunState, StageAttempt, StageResult, Blueprint, load_runs, runs_dir}`; `worktrees::Task`.
- Produces:
  - `pub(crate) struct BoardEntry { pub run: Run, pub task_id: String, pub task_name: String, pub task_slug: String, pub newest: bool }`
  - `pub(crate) fn load_board(tasks_root: &Path, tasks: &[worktrees::Task]) -> Vec<BoardEntry>`: every run of every non-archived single-member task; `newest` marks each task's newest run by `(created_at, id)`.
  - `pub(crate) enum Group { NeedsYou, Running, Failed, Done }` with `pub(crate) fn group_of(run: &Run) -> Group` (`AwaitingApproval`/`NeedsYou` → NeedsYou; `Running` → Running; `Failed` → Failed; `Completed` → Done).
  - `pub(crate) fn grouped(entries: &[BoardEntry]) -> Vec<(Group, Vec<&BoardEntry>)>`: in the order NeedsYou, Running, Failed, Done; empty groups left out; newest first within a group.
  - `pub(crate) fn row_line(run: &Run, now_secs: u64) -> String`, always one line (newlines → spaces): `"<stage> ready for approval"`; ask → the question; stall → the stall question; `"<stage> · <elapsed>"` with elapsed as `"45s"`, `"4m"`, `"1h 5m"`; `"<stage> failed: <reason>"`; `"PR #<n> draft"` when the handoff's `pr_url` ends in `/pull/<n>`; `"answered, no change"` when completed with no `pr_url`.
  - `pub(crate) enum RowAction { None, Approve, Retry, Answer }` and `pub(crate) fn row_action(run: &Run, held: bool, newest: bool) -> RowAction` (`held` = this instance holds the run's lease, or the run is not loaded here; an action on a run not loaded goes through `factory_load_run`, which refuses with an error note when another instance holds it): `None` unless `held && newest`; then AwaitingApproval → Approve, ask → Answer, stall or Failed → Retry, else None.
  - `pub(crate) fn pr_url(run: &Run) -> Option<String>`, `pub(crate) fn pr_number(url: &str) -> Option<u64>`.
  - `pub(crate) fn display_stamp(stamp: &str, now_secs: u64, offset_secs: i32) -> String`: local `"HH:MM"` when the same local day as now, else `"Mon DD HH:MM"` (e.g. `"Nov 25 21:06"`); an unparsable stamp is returned unchanged. *(As built since aa48059: a local 12-hour clock, `4:55am`, `Nov 26, 9:46pm`, `Nov 26 2025, 9:46pm`.)* The caller gets `offset_secs` once at startup (`time::UtcOffset::current_local_offset()` is unreliable in a multithreaded process on macOS; use what the app already uses for local time if anything, else `libc::localtime_r` once, falling back to 0).
  - `pub(crate) enum StageMark { NotReached, Visited, Current(CurrentTone) }`, `pub(crate) enum CurrentTone { Running, Waiting, Failed }`, `pub(crate) fn stage_mark(run: &Run, stage: &str) -> StageMark` (a completed run's stages are all `Visited` or `NotReached`).
  - `pub(crate) fn attempt_outcome(run: &Run, index: usize) -> String`: `"done → <next>"`, `"asked a question"`, `"failed: <reason>"`, `"stalled: <stall question>"` (the current attempt of a stalled run), `"running"`; one line.
  - `pub(crate) fn stage_tab_title(label: &str, stage: &str, finished: bool) -> String`, `label` the short name an ordinary tab of the agent shows: `"Claude · triage"`, finished `"✓ Claude · triage"` (owner ruling).

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn groups_in_order_and_newest_first() { /* NeedsYou, Running, Failed, Done; an empty group absent */ }
#[test] fn board_skips_an_unreadable_run_and_keeps_the_rest() { /* one task: run-1 good, run-2 `{"id":` (half written), run-3 good; a second task with one good run → three entries, run-3 marked newest */ }
#[test] fn board_marks_each_tasks_newest_run_and_leaves_out_archived_tasks() {}
#[test] fn row_line_is_one_line() {
    // NeedsYou { question: "Which?\nThe View menu\nor File?" } → "Which? The View menu or File?"
    // Failed { stage: "implement", reason: "a\nb" } → "implement failed: a b"
}
#[test] fn row_line_for_each_state() {
    // AwaitingApproval spec → "spec ready for approval"; Running implement started 240s ago → "implement · 4m";
    // Completed with pr_url ".../pull/213" → "PR #213 draft"; Completed without → "answered, no change"
}
#[test] fn row_action_needs_the_lease_and_the_newest_run() {
    // AwaitingApproval: (held, newest) → Approve; (!held, newest) → None; (held, !newest) → None
    // ask → Answer; stall → Retry; Failed → Retry; Running → None
}
#[test] fn display_stamp_adds_the_date_when_not_today() {
    // now = 2026-11-26 10:00 UTC, offset 0: stamp 2026-11-26 09:06 → "09:06"; 2026-11-25 21:06 → "Nov 25 21:06"
    // offset -5h: 2026-11-26 03:00 UTC is Nov 25 22:00 local, now 2026-11-26 15:00 UTC → "Nov 25 22:00"
    // "garbage" → "garbage"
}
#[test] fn stage_marks_follow_the_run() {}
#[test] fn attempt_outcomes() {}
#[test] fn stage_tab_titles() { assert_eq!(stage_tab_title("Claude", "triage", true), "✓ Claude · triage"); }
```

- [ ] **Step 2: Run to see them fail** — `cd crates/harness-app && cargo test factory_board` → FAIL.
- [ ] **Step 3: Implement `factory_board.rs`.**
- [ ] **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** (`feat(app): model the factory board: groups, row text and stage marks`)

---

### Task 8: Host the Factory view: sidebar entry, center switch, run-bar buttons

**Files:**
- Create: `crates/harness-app/src/workspace/ui/factory_view.rs` (state and the frame; Task 9 fills the panes)
- Modify: `crates/harness-app/src/workspace.rs` (field), `workspace/ui.rs` (`mod factory_view;`), `workspace/render.rs` (center and tool panel), `workspace/ui/sidebar.rs` (entry, selection highlight, clicks), `workspace/ui/center.rs` (run bar)
- Test: inline tests for pure helpers

**Interfaces:**
- Consumes: Task 7 `load_board`, `BoardEntry`, `group_of`, `row_action`; Task 5 run-keyed actions and `factory_newest_run_id`.
- Produces:
  - `pub(crate) struct FactoryView { pub chosen: Option<String>, pub open_stage: Option<String>, pub expanded: HashSet<(usize, Expand)>, pub board: Vec<BoardEntry>, pub refreshed: Instant, pub feedback: Entity<Editor>, pub answer: Entity<Editor> }`, `pub(crate) enum Expand { Prompt, Inputs, Result }`.
  - `HarnessWorkspace.factory_view: Option<FactoryView>`, not persisted.
  - `pub(crate) fn open_factory_view(&mut self, run_id: Option<&str>, focus_answer: bool, window, cx)`: builds the board, chooses `run_id` or the first listed run, opens its current stage, focuses the answer box when asked.
  - `pub(crate) fn close_factory_view(&mut self, cx)`.
  - `pub(crate) fn refresh_factory_board(&mut self, cx)`: reloads the board; called after every `save_factory_run` while the view is open, and from a 5 s timer task that exists only while the view is open.
  - `pub(crate) fn factory_summary(entries: &[BoardEntry], now_secs: u64, offset_secs: i32) -> (usize, String)`: the need-you count and the entry's second line, e.g. `"1 running · 4 done today"` (parts with 0 left out; `""` when both are 0).
  - Sidebar: a Factory row under STATS and above TASKS, shown whenever `!self.data.repos.is_empty()`; the amber "N need you" pill when N > 0; drawn selected while `factory_view.is_some()`. Every other row's `selected` test adds `&& self.factory_view.is_none()`. Clicking any task, project or archived row calls `close_factory_view` before its existing action.
  - `render.rs`: while `factory_view.is_some()`, the center child is the Factory view and the tool panel and its splitter are not drawn (prefs unchanged).
  - Run bar: adds **Open in Factory** (always) and, for an ask, **Answer** in place of Retry, which calls `open_factory_view(Some(run), true, ..)`. `FactoryBarAction` gains `Answer`; `factory_bar_state` returns it when `run.is_asking()`.
  - Empty state: "No factory runs yet" and **Start a factory run**, which opens the New Task dialog with `factory: true` and the selected task's project (else the first project) chosen.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn summary_counts_need_you_and_today() { /* 2 need-you, 1 running, 4 completed today, 1 yesterday → (2, "1 running · 4 done today") */ }
#[test] fn bar_offers_answer_for_an_ask() { /* factory_bar_text(asking run, true).1 == FactoryBarAction::Answer; stall → Retry */ }
```

- [ ] **Step 2: Run to see them fail.**
- [ ] **Step 3: Implement.** The view's frame is two columns (list 250 px, the rest for the run) with placeholders Task 9 replaces.
- [ ] **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS. Launch the scratch app (Task 12 setup) and check the entry opens and closes the view and the tool panel comes back.
- [ ] **Step 5: Commit** with CHANGELOG Added "A Factory entry in the sidebar opens a view of every factory run." (`feat(app): add the Factory view's sidebar entry and frame`)

---

### Task 9: The run list, the graph and the stage record

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs`
- Create: `crates/harness-app/src/workspace/ui/factory_graph.rs`
- Test: inline tests for the pure geometry in `factory_graph.rs`

**Interfaces:**
- Consumes: Task 3 `layout`, `reruns_for`, `Run::path`, `Edge`, `EdgeKind`; Task 7 `grouped`, `row_line`, `row_action`, `stage_mark`, `attempt_outcome`, `display_stamp`, `pr_url`; Task 5/6 actions; `LiveRun.blueprint` / snapshot (`load_blueprint_snapshot`) for runs not in memory; `kept_prompt_path`.
- Produces:
  - `pub(crate) struct GraphGeometry { pub boxes: Vec<(String, Bounds<Pixels>)>, pub edges: Vec<EdgePath> }`, `pub(crate) struct EdgePath { pub from: String, pub to: String, pub points: Vec<Point<Pixels>>, pub taken: bool, pub dashed: bool, pub when: Option<String>, pub label: Option<&'static str> }`.
  - `pub(crate) fn graph_geometry(l: &Layout, taken: &[(String, String)], width: Pixels) -> GraphGeometry`: box 100×44 px at 1.0 scale, column gap 50 px, row gap 30 px; scale to fit `width` but not below 0.8 (below that the graph scrolls sideways at 0.8). Forward edges between adjacent columns: cubic from the right-middle of one box to the left-middle of the next. Forward edges skipping columns: route below all boxes. Back edges: route above. Self-loops: an arc on top of the box, `label` `"feedback"` or `"retry"`. `taken` marks an edge whose `(from, to)` is in the run's path. A pair in `taken` with no blueprint edge gets a dashed edge.
  - Rendering:
    - **List:** `grouped(..)` with group headers (`NEEDS YOU (2)` style), rows with the task name, `row_line`, and the `row_action` button; clicking a row sets `chosen`; a button acts without changing `chosen`. A run not held by this instance shows `(another openOrchestra instance is running it)` on its row; a non-newest Failed run shows `replaced by a later run`. Header `FACTORY` and `N running`. A Done row with a PR opens it in the browser on click of its `PR #N draft` text; an answer-only row's tooltip is the triage `answer` output; a Failed row's Retry tooltip is "Reruns the stage with this run's own prompt. To use a changed prompt, start a new run.".
    - **Graph:** header with the task name, `task <name> · <blueprint name>`, the snapshot note when set, and **Open task**. Boxes show the stage name, the worker (agent display name, or `app` for the foreman), and a status line (`✓ <agent> · <duration>`, `⏸ needs approval`, `● running`, `failed`, `not reached`, `N attempts` when >1). Colours: taken edges `hx.green`, not taken grey (`hx.border`-like), current box `hx.accent` running / `hx.amber` waiting / `hx.red` failed. Hovering an edge shows its `when` as a tooltip (hit-test the edge's polyline within 6 px). Clicking a box sets `open_stage`.
    - **Stage record:** per the spec's "The stage record": header, attempts newest first with `display_stamp` times, corrections, nudges, `attempt_outcome`, exchanges under each attempt, and Prompt / Inputs / Result toggles (prompt read from `kept_prompt_path`, else "prompt not kept") and **Tab** (closes the view, selects the task and activates the attempt's tab; disabled "tab closed" when gone). Expanded text is selectable and scrolls inside the panel (max height 240 px). Controls for the current stage only, by state: approval → feedback editor + **Send feedback** (disabled while empty) + **Approve**; ask → the question, answer editor + **Send answer** (disabled while empty); stall or failed → **Retry**. None of them when `row_action` is `None`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn default_graph_fits_and_marks_the_taken_path() {
    // layout(builtin, reruns_for(builtin, None)), taken [(triage,spec),(spec,implement),(implement,handoff)], width 700px
    // → 4 boxes left to right with equal y; edge triage→spec taken; triage→handoff not taken and routed below (its middle points' y > every box bottom)
}
#[test] fn a_narrow_graph_stops_shrinking_at_0_8() { /* width 200px → box width == 80px */ }
#[test] fn an_off_blueprint_step_is_dashed() { /* taken has (implement, triage) with no such route → one dashed, taken edge */ }
#[test] fn feedback_loop_is_labelled() {}
```

- [ ] **Step 2: Run to see them fail.**
- [ ] **Step 3: Implement** the geometry, then the three panes. Edges paint in a `canvas` under absolutely positioned box elements (`role(Button)`, `aria_label("<stage> stage")`).
- [ ] **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS. In the scratch app, with an M1 run on disk, compare the view against the mockup (screenshot via computer use, Task 12).
- [ ] **Step 5: Commit** with CHANGELOG Added "The Factory view draws each run's workflow, the path it took, and every stage's attempts, prompt, inputs and result." (`feat(app): draw factory runs, their graphs and stage records`)

---

### Task 10: Approval marks in the start dialog

**Files:**
- Modify: `crates/harness-app/src/workspace.rs` (`NewTaskDialog`), `workspace/ui/new_task.rs`, `workspace/actions/tasks.rs`
- Test: inline test in `actions/tasks.rs` or `factory.rs`

**Interfaces:**
- Consumes: Task 2 `Run::start(.., approvals, ..)`, Task 5 `start_factory_run(.., approvals, ..)`.
- Produces:
  - `NewTaskDialog.approvals: BTreeMap<String, bool>`, preset when "Run as factory" is ticked from `self.factory.blueprint`: every stage in `stage_order()` that is not foreman, value `stage.approval`.
  - `pub(crate) fn approval_rows(bp: &Blueprint) -> Vec<(String, bool)>` in `workspace/factory.rs`.
  - `pub(crate) fn toggle_new_task_approval(&mut self, stage: &str, cx)`.
  - Under the "Run as factory" checkbox, while it is ticked: one row per stage, `<stage>` and a checkbox "Ask me before moving on" (the same checkbox look as "Run as factory").
  - `submit_new_task` passes the map to `start_factory_run`.

- [ ] **Step 1: Write the failing test**

```rust
#[test] fn approval_rows_list_agent_stages_with_their_marks() {
    assert_eq!(approval_rows(&Blueprint::builtin()), vec![("triage".into(), false), ("spec".into(), true), ("implement".into(), false)]);
}
```

- [ ] **Step 2: Run to see it fail.** **Step 3: Implement.** **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG Added "Choose which factory stages wait for your approval when you start a run." (`feat(app): choose a run's approval stops in the New Task dialog`)

---

### Task 11: Stage tabs, the waiting pill, finished alerts and task-row chips

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs`, `workspace/state/tabs.rs` (title on open), `workspace/state/alerts.rs`, `conductor/mod.rs`, `workspace/ui/sidebar.rs`
- Test: inline tests

**Interfaces:**
- Consumes: Task 7 `stage_tab_title`, `stage_mark`; Task 3 `layout` (column order for chips).
- Produces:
  - `open_agent_tab_at` gains `title: Option<String>` (or a sibling `open_agent_tab_titled`); `start_factory_stage` passes `stage_tab_title(stage, agent_display(kind), false)`. When an attempt finishes (any `finished_at` set, or the run moves to a later attempt), its tab's title becomes the `finished` form. Tab titles are part of saved panes, so a restart keeps them.
  - `pub(crate) fn factory_finished_tab(&self, root: &Path, tab_id: Option<u64>) -> bool`: the tab ran an attempt that is finished.
  - `Conductor::root_state_where(&self, root: &Path, keep: impl Fn(&AgentTarget) -> bool) -> AgentState`; wherever `agent_status` is filled from `root_state`, finished factory tabs are left out, so they no longer hold the task's waiting pill.
  - Finished alerts: `factory_owns_tab` becomes `factory_active_owns_tab`: true only while the owning run `is_active()`. Once a run is completed or failed its tabs alert as ordinary agent tabs.
  - `pub(crate) fn chip_marks(bp: &Blueprint, run: &Run) -> Vec<(String, StageMark)>`: agent and foreman stages in `layout` column order (then row), each with `stage_mark`.
  - Task row: while the task's newest run is not completed, a row of chips under the name (`Visited` green, `Current` in its tone colour, `NotReached` grey; 9 px text). A completed run with a PR shows nothing extra (the existing PR badge covers it).

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn root_state_where_drops_filtered_tabs() { /* two tabs in one root: Waiting (filtered) and Idle → Idle */ }
#[test] fn a_finished_runs_tabs_alert_again() { /* owns_tab true while Running, false after Completed */ }
#[test] fn chips_follow_the_layout_order() { /* builtin, run at spec → [(triage,Visited),(spec,Current(Waiting)),(implement,NotReached),(handoff,NotReached)] */ }
```

- [ ] **Step 2: Run to see them fail.** **Step 3: Implement.** **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Investigate M1's unexplained selected-tab change** (a background pane's active tab moved 11 → 12 in M1's run 4 when a stage tab opened). `open_agent_tab_with` passes `activate: false` for stage tabs; check `shows_new_tab` and `attach_tab_with` for a path that still activates. Fix it here if the cause is in factory or tab-opening code, with a test; otherwise add a line to this plan's follow-ups.
- [ ] **Step 6: Commit** with CHANGELOG Changed "Factory stage tabs are named for their stage, finished ones are ticked, and task rows show a run's stages." (`feat(app): label factory stage tabs and show run stages on task rows`)

---

### Task 11a: Explain what to review before approving

Added 2026-11-26 at the owner's request, after seeing the Factory view: an approval must say what needs reviewing.

**Files:**
- Modify: `crates/harness-app/src/workspace/factory_board.rs` (pure brief model), `crates/harness-app/src/workspace/ui/factory_record.rs` (render)
- Test: inline tests in `factory_board.rs`

**Interfaces:**
- Consumes: the run's drawing blueprint (Task 9's `DrawnWorkflow` cache); `open_in_editor(file, line, window, cx)` in `workspace/state/tabs.rs`; the run-keyed `factory_approve` / `factory_send_feedback`.
- Produces:
  - `pub(crate) struct ReviewItem { pub name: String, pub description: String, pub value: Option<String>, pub path: Option<String> }`
  - `pub(crate) struct ReviewBrief { pub heading: String, pub actions: String, pub items: Vec<ReviewItem>, pub moves_on_when: Option<String> }`
  - `pub(crate) fn review_brief(bp: &Blueprint, run: &Run, worktree: Option<&Path>) -> Option<ReviewBrief>`: `Some` only while the run is `AwaitingApproval`. `heading` = `"<stage> is waiting for your approval"`. `actions` = `"Review what it produced below. Approve starts <next>; Send feedback runs <stage> again with your note."` where `<next>` is the current attempt's `Done { next }`. `items`: every declared output of the stage, in blueprint order, with the blueprint description and `value_text` of the returned value (`None` → shown as "not given"). `path` is `Some(value)` when `worktree` is given and `worktree.join(value)` is an existing regular file inside the worktree (reject absolute paths and `..` components). `moves_on_when` = the `when` of the stage's route to `<next>`.
  - Render: in the stage record, above the feedback box while the current stage awaits approval: the heading (bold), the actions line, each item as `name` + description (dim) + the value in a read-only, selectable editor (scrolls past about 12 lines; "not given" when `None`), an **Open** button on items with a `path` (closes the view, selects the task, `open_in_editor(path relative to the worktree, None, ..)`), then "Moves on when: <when>". The brief replaces nothing else in the record.
  - The file-existence check runs in `sync_factory_view` (not in render); cache the brief with the drawn workflow.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn review_brief_for_a_waiting_spec() {
    // builtin blueprint; run AwaitingApproval at spec with Done { next: implement, outputs: { spec_path: "docs/x.md", decisions: "Chose A" } }
    // worktree = temp dir containing docs/x.md
    // heading == "spec is waiting for your approval"
    // actions == "Review what it produced below. Approve starts implement; Send feedback runs spec again with your note."
    // items names == ["spec_path", "decisions"], descriptions from the blueprint, values Some(..)
    // items[0].path == Some("docs/x.md"), items[1].path == None
    // moves_on_when == Some("The spec is written and committed.")
}
#[test] fn review_brief_marks_a_missing_output_and_refuses_escaping_paths() {
    // outputs only { spec_path: "../outside.md" } → decisions value None; spec_path path None
}
#[test] fn no_review_brief_unless_awaiting_approval() { /* Running and Completed → None */ }
```

- [ ] **Step 2: Run to see them fail.** **Step 3: Implement.** **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG Added "A factory stage waiting for approval now says what to review: what it produced and what each button does." (`feat(app): explain what to review before approving a factory stage`)

---

### Task 11b: Open questions for the reviewer

Added 2026-11-26 at the owner's request. Design: "Open questions for the reviewer".

**Files:**
- Modify: `crates/factory/blueprints/default/blueprint.yaml` (spec outputs), `crates/factory/blueprints/default/stages/spec.md` (prompt), `crates/factory/src/run.rs`, new `crates/factory/src/review.rs` (+ `lib.rs`)
- Modify: `crates/harness-app/src/workspace/factory_board.rs`, `crates/harness-app/src/workspace/factory.rs`, `crates/harness-app/src/workspace/ui/factory_record.rs`, `crates/harness-app/src/workspace/ui/factory_view.rs`
- Test: inline tests in each

**Interfaces:**
- Produces (factory crate):
  - `pub struct OpenQuestion { pub question: String, pub options: Vec<String>, pub recommended: Option<String>, pub why: Option<String> }`
  - `pub fn parse_open_questions(value: &serde_json::Value) -> Option<Vec<OpenQuestion>>`: a list, or a string holding a JSON list; `None` when malformed (not a list, or an entry without a non-blank `question`). Blank `recommended`/`why` → `None`.
  - `pub struct ReviewAnswer { pub question: String, pub answer: String, pub recommended: bool }` (Serialize/Deserialize/Clone/PartialEq/Debug)
  - `StageAttempt.review_answers: Vec<ReviewAnswer>` (`#[serde(default)]`)
  - `pub fn answers_feedback(answers: &[ReviewAnswer], note: Option<&str>) -> String`: exactly `"Answers to your open questions:\n- <question>: <answer>\n..."`, then a blank line and the note when the note is non-blank.
  - `impl Run { pub fn send_answers(&mut self, bp: &Blueprint, answers: Vec<ReviewAnswer>, note: Option<&str>, now: &str) -> Step }`: valid only in `AwaitingApproval`; records the answers on the current attempt, then reruns the stage exactly as `send_feedback` does with `answers_feedback(..)` as the text. Otherwise `Step::Park`.
  - `impl Run { pub fn approve_with(&mut self, bp: &Blueprint, answers: Vec<ReviewAnswer>, now: &str) -> Step }`: records the answers (all `recommended: true`), then `approve`. Refused (`Park`, nothing recorded) if any answer is not recommended.
- Blueprint: the spec stage's `outputs` gains the line `open_questions: a JSON list of the decisions you could not make yourself, each {"question", "options" (optional), "recommended", "why"}; [] when there are none.` The spec prompt gains a step telling the agent to list every decision it could not make in `open_questions` with options and a recommendation, and, when `feedback` starts with "Answers to your open questions:", to apply those answers to the spec and drop them from `open_questions`.
- App:
  - `factory_board::ReviewBrief` gains `questions: Option<Vec<OpenQuestion>>` (from the `open_questions` output); that output is left out of `items` when it parses, kept as a raw item when it doesn't.
  - `pub(crate) fn answers_match(questions: &[OpenQuestion], chosen: &[Option<String>]) -> bool` (every chosen answer is `Some` and equals that question's `recommended`).
  - `FactoryView` keeps the chosen answers per (run id, attempt index): `Vec<Option<String>>` preset to each `recommended`, plus one "Other…" single-line editor per question (created in sync like the value editors). Typing in Other sets that question's answer to the trimmed text (empty → back to unanswered).
  - Run-keyed actions `factory_send_answers(run_id, answers, note, window, cx) -> bool` and `factory_approve_with(run_id, answers, window, cx) -> bool`, guarded like the others. The record's Approve calls `factory_approve_with` when the brief has questions, else `factory_approve`.
  - Render: a card per question (question bold; "Recommended: <answer> — <why>" dim; option buttons, selected one accent; the Other box), then the buttons: **Send answers** (primary) when `!answers_match`, with **Approve** disabled and the tooltip "You changed an answer. Send it so the spec takes it in."; otherwise **Approve** primary as today. **Send feedback** stays and, when questions exist, sends the answers too (`factory_send_answers` with the box text as the note). Attempt records show their `review_answers` under the attempt.

- [ ] **Step 1: Write the failing tests** (factory crate)

```rust
#[test] fn parses_open_questions_from_a_list_or_a_string() {
    let v = serde_json::json!([{"question":"Which menu?","options":["View","File"],"recommended":"View","why":"It holds toggles"}]);
    assert_eq!(parse_open_questions(&v).unwrap()[0].recommended.as_deref(), Some("View"));
    assert_eq!(parse_open_questions(&serde_json::json!(v.to_string())).unwrap().len(), 1);
    assert_eq!(parse_open_questions(&serde_json::json!([])), Some(vec![]));
}
#[test] fn malformed_open_questions_are_none() { /* {"q":1}, [{"options":[]}], [{"question":"  "}], "not json" → None */ }
#[test] fn answers_feedback_lists_each_answer_then_the_note() {
    // [("Which menu?","File",false)], Some("also rename it") →
    // "Answers to your open questions:\n- Which menu?: File\n\nalso rename it"
    // note None or "  " → no trailing blank line + note
}
#[test] fn send_answers_reruns_the_stage_with_the_answers_as_feedback() {
    // builtin; AwaitingApproval at spec; send_answers → Start { stage: "spec", attempt: 2 }
    // attempt 1 review_answers recorded; attempt 2 inputs["note"] (the input send_feedback fills) == answers_feedback(..)
}
#[test] fn approve_with_records_recommended_answers_and_refuses_a_changed_one() {}
#[test] fn m1_attempts_load_without_review_answers() {}
```

App tests (`factory_board.rs`):

```rust
#[test] fn review_brief_turns_open_questions_into_cards() { /* questions Some(1), open_questions absent from items */ }
#[test] fn a_malformed_open_questions_stays_a_raw_item() {}
#[test] fn answers_match_only_when_every_answer_is_the_recommendation() {
    // [Some("View")] vs recommended View → true; [Some("File")] → false; [None] → false; no recommendation + Some("x") → false
}
```

- [ ] **Step 2: Run to see them fail.** **Step 3: Implement** (factory crate first, then the app). **Step 4: Run** `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check`, then `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG Added "A spec waiting for approval lists its open questions with options and a recommendation; changing an answer sends it back so the spec takes it in." (`feat(factory): open questions for the reviewer, answered in the Factory view`)

---

### Task 11c: Polish the Factory view

Added 2026-11-26 at the owner's request. Design: "Polish pass". Visual only; behaviour and copy unchanged.

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/factory_graph.rs`, `factory_view.rs`, `factory_record.rs`
- Test: inline tests for the geometry change

**Interfaces:**
- `graph_geometry` (as built, after the owner's ruling): boxes a fixed 150 × 46 px that never scale up; scale `width / natural_width` clamped to `[0.8, 1.0]`, so a narrow pane shrinks the graph to 0.8× and then scrolls; a wide one stretches the column gaps from 50 px up to 3× instead. Box text: stage name 13 px, status line 11 px, multiplied by the scale; an agent stage's box shows its agent's icon.
- Run header: the run's `request` (first three lines; a **Show all** / **Show less** toggle when longer), then `task <name> · <workflow> · started <display_stamp>`, a state pill (the group colour) and **Open task**. *(As built since aa48059: the meta line is the state pill, then repo · task · workflow · started · `running for …`. The 2026-11-27 redesign, `docs/superpowers/plans/2026-11-27-factory-view-redesign.md`, then moved the task name into the title.)*
- List rows: an 8 px state dot in the group's colour (Needs you amber, Running accent, Failed red, Done green), task name, `row_line`, and right-aligned time (`elapsed_text` while running, else `display_stamp` of the last attempt's finish); 10 px vertical padding; hover `surface_hover`; selected keeps its fill plus a 2 px accent left border.
- Stage record: three cards (rounded, `bg1`, 1 px border, 12 px padding, 12 px gap): **Review** (the brief and questions, only while awaiting approval), **Attempts** (line 1: `#N  start → finish  ·  N corrections · N nudges  ·  outcome`; line 2: Tab / Prompt / Inputs / Result as small quiet buttons; expanded parts below), **Actions** (the feedback or answer box and buttons). The area below the graph scrolls as one.

- [ ] **Step 1: Write the failing test** for a wide pane (default layout, width 1400 px → scale 1.0, boxes still 150 px wide, the column gaps stretched to fill it, at most 3× their natural 50 px) and update `default_graph_fits_and_marks_the_taken_path` to match.
- [ ] **Step 2: Run to see it fail.** **Step 3: Implement.** **Step 4: Run** `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG Changed "The Factory view's graph fills its pane, runs show their request, and the stage record is laid out in cards." (`feat(app): polish the Factory view`) *(That Changed line is gone since 09f1036: the factory never shipped, so its lines became the single factory Added set.)*

---

### Task 11d: What each stage does

Added 2026-11-27 at the owner's request. Design: "What each stage does".

**Files:**
- Modify: `crates/factory/src/blueprint.rs` (field, parse, `to_yaml`), `crates/factory/blueprints/default/blueprint.yaml` (texts)
- Modify: `crates/harness-app/src/workspace/factory_board.rs` (lookup), `crates/harness-app/src/workspace/ui/factory_record.rs` and `factory_view.rs` (render)
- Test: inline tests

**Interfaces:**
- `Stage.about: Option<String>`; `RawStage.about: Option<String>` (`deny_unknown_fields` stays, so `about` must be an explicit field); blank → `None`; `to_yaml` writes it when `Some`.
- The four default texts exactly as the design gives them.
- `pub(crate) fn stage_about(bp: &Blueprint, stage: &str) -> Option<String>` in factory_board.rs: the stage's own `about`; else, when the stage name is one of the built-in blueprint's and the run's blueprint has no `about` for it, the built-in text; else `None`.
- Render: the stage record header gets the `about` line under the stage name (dim, wraps); the graph box's tooltip is the `about` text (keep the icon's agent-name tooltip on the icon itself).

- [ ] **Step 1: Write the failing tests**

```rust
// factory crate
#[test] fn builtin_stages_say_what_they_do() { /* Blueprint::builtin().stage("spec").unwrap().about starts with "Writes a short spec" */ }
#[test] fn about_round_trips_through_to_yaml_and_blank_is_none() {}
// app
#[test] fn stage_about_falls_back_to_the_builtin_for_old_snapshots() { /* a builtin clone with about cleared → builtin text for "spec"; a custom stage "build" with none → None */ }
```

- [ ] **Step 2: Run to see them fail.** **Step 3: Implement.** **Step 4: Run** `cargo test -p factory && cargo clippy -p factory --all-targets -- -D warnings && cargo fmt -p factory --check`, then `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings` → PASS.
- [ ] **Step 5: Commit** with CHANGELOG Added "Each factory stage says what it does, in the Factory view." (`feat(factory): say what each stage does in the Factory view`)

---

### Task 12: Live check in the scratch app (controller, with the owner)

Not for a subagent. The controller runs it from the desktop app session.

- [ ] **Step 1:** Rebuild and refresh the scratch bundle `/tmp/oo-lt/OO Factory Test.app` from `crates/harness-app` (its launcher already isolates HOME, `TMUX_TMPDIR` and passes the gh token). Never touch the owner's own apps or tmux server.
- [ ] **Step 2:** Get computer-use access to the scratch app only and take screenshots with `app_screenshot`; if screenshots fail, fall back to the bounds probes M1 used and say so.
- [ ] **Step 3: Run the spec's checks** against `omarpr/oo-factory-sandbox`:
  1. A request that needs a spec parks at spec; the Factory entry shows "1 need you"; the record's review brief names `spec_path` and `decisions` and **Open** opens the spec; **Approve** from the list; implement and handoff run; a real draft PR opens; the graph shows triage → spec → implement → handoff in green.
  2. **Send feedback** on a spec: a second spec attempt appears in its record, with the feedback loop lit.
  3. An ask answered from the view: the same agent carries on (one attempt, an exchange shown). Then an ask whose agent tab was closed first: the answer starts a fresh attempt.
  4. An approval mark changed in the start dialog (spec off) takes effect.
  5. Open questions: a spec with open questions shows cards; changing an answer turns Approve into Send answers, and the rerun spec takes the answer in.
  6. The polish pass reads well at the owner's window size.
  7. Stage tab titles, ✓ on finished tabs, no waiting pill held by finished tabs, chips on the task row.
  8. Also retry `test4` (M1's leftover) to confirm the M1 handoff opens its PR.
- [ ] **Step 4:** Record the outcome and any follow-ups at the end of this plan, as M1 did; commit (`docs(factory): record M2 outcome and follow-ups in the plan`).

---

## Follow-ups

- M1's selected-tab change in a background pane (active 11 → 12 in run 4) is still unexplained. Task 11 ruled out the attach path: `open_agent_tab_at` has passed `activate: false` since fab7321, which predates the live runs. It also ruled out `shows_new_tab`, which found no dangling `active` in a live pane. It did find that restoring a pane rebuilt editor, chat and diff tabs under fresh ids and lost a saved active tab among them; that is fixed in d7db2dc. That fix gives N → N+1 only when the pane has no live agent tab, so it does not account for run 4's later stages. Watch for it in the Task 12 live runs.
