# Factory workflow editor — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Workflows page under Factories where built-in workflows are read-only and duplicable, and your workflows are edited in a side panel with the graph as a live preview, saved only when the runner would load them.

**Architecture:** `crates/factory` gains a folder writer/reader for workflows and a pure edit module (operations, problems and warnings, naming). The app's workflow loading returns structured sources; a small store module does saving, duplicating, deleting and drafts on disk; the page is a flag over the center like the Factory view, reusing its graph geometry.

**Tech Stack:** Rust 2021, serde + `serde_yaml_ng`, serde_json; GPUI in the app (the New Task dialog's rows, pickers and multi-line `task_input` are the control reference).

**Spec:** `docs/superpowers/specs/2026-11-27-factory-workflow-editor-design.md`. Mockup B: `.superpowers/brainstorm/69137-1795812748/content/editor-layout.html` (local). Conventions: `docs/superpowers/plans/2026-11-27-factory-2b-request-to-ready-pr.md`.

## Global Constraints

- All work on `feat/software-factory`. No new branch, no worktree, no push, no PR.
- `crates/factory` stays headless (no gpui), no clock, no randomness; callers pass timestamps. It stays `cargo fmt`-clean (`cargo fmt -p factory --check`).
- Never run `cargo fmt` in `crates/harness-app`. Build and test it from its own directory: `cd crates/harness-app && cargo test && cargo clippy --all-targets -- -D warnings`. `cargo test -p factory` and `cargo clippy -p factory --all-targets -- -D warnings` from the root.
- Built-ins are never written: Request to PR and Request to Ready PR are read-only (owner's choice B).
- Paths fixed by the spec: your workflows `~/.openorchestra/factory/workflows/<folder>/blueprint.yaml` with `stages/<stage>.md`; drafts `~/.openorchestra/factory/drafts/<folder>.json`; deleted `~/.openorchestra/factory/deleted/<folder>-<timestamp>/`; the legacy file `~/.openorchestra/factory/blueprint.yaml` (its folder is `factory/`). All under the app's data dir (`data_dir`), never a hard-coded home.
- Copy fixed by the spec: sidebar entry `Workflows`; header `unsaved changes`; buttons `Duplicate`, `Discard`, `Save`, `Rename`, `Delete`, `+ Stage`, `+ Route`, `Delete stage`; delete question `Delete ‘<name>’? Runs that used it keep their own copy.`; shadow note `replaces the built-in ‘<name>’`; copy names `<name> (copy)`, then `<name> (copy 2)`, …; checkbox `Ask me before moving on`; agent choices `Task's agent`, `Claude Code`, `Codex`, `Pi`, `Other agent`; job choices `Deliver`, `Open PR`, `Watch CI`.
- Effort lists fixed by the spec: Claude Code `low, medium, high, xhigh, max`; Codex `minimal, low, medium, high, xhigh`; Pi `off, minimal, low, medium, high, xhigh, max`; Task's agent / Other agent: the union in that order without duplicates; plus an empty "Default".
- Saving never touches run snapshots; a saved file always parses with `Blueprint::parse`.
- Every user-visible commit adds one line under `## Unreleased` → `### Added` in `CHANGELOG.md` only where a task says so.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. No amends.
- Subagents never launch the app; the live check is Task 6, controller-only.

## Review Focus

1. **Renaming a stage that other stages route to, or that is the start** keeps every route and the start pointing at the new name (Task 2 test `rename_rewrites_routes_and_start`).
2. **A save interrupted half-way** (a prompt file written, the YAML not) never leaves a workflow that loads with mismatched prompts: the YAML is written last, by rename (Task 3 test `save_writes_prompts_then_yaml_and_removes_stale_prompts`).
3. **A workflow whose name collides after a rename** with a built-in or another of yours cannot be saved (Task 2 test `name_must_differ_from_every_other_workflow`).
4. **A draft for a workflow whose file was deleted or changed by hand** does not overwrite it silently: opening restores the draft but Save asks when the file's hash differs (Task 3 test `changed_on_disk_is_detected_by_hash`).
5. **Switching a stage from Agent to App and back** leaves no stray agent/model/effort/max_rounds on an app stage (the loader rejects them) (Task 2 test `worker_switch_clears_fields_the_other_worker_rejects`).

---

### Task 1: Workflows as folders

**Files:**
- Modify: `crates/factory/src/blueprint.rs`, `crates/factory/src/lib.rs`

**Interfaces:**
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct WorkflowFolder { pub yaml: String, pub prompts: BTreeMap<String, String> }` — keys are paths relative to the folder (`stages/<stage>.md`).
  - `impl Blueprint { pub fn to_folder(&self) -> WorkflowFolder }` — the canonical file form like `to_yaml`, except each agent stage with a non-empty prompt gets `prompt: { file: stages/<stage>.md }` and its text in `prompts`; foreman stages keep inline prompts.
  - `impl Blueprint { pub fn from_folder(folder: &WorkflowFolder) -> Result<Blueprint, BlueprintError> }` — `parse(&folder.yaml, resolver over folder.prompts)`.
- [ ] **Step 1: Failing tests** (inline): `builtins_round_trip_through_folders` (each of `Blueprint::builtins()` → `to_folder` → `from_folder` equals the original); `agent_prompts_become_files_and_app_prompts_stay_inline` (Request to Ready PR: `prompts` keys are exactly the agent stages' `stages/<name>.md`; the YAML contains `file: stages/self_review.md` and no foreman `file:`); `a_missing_prompt_file_is_a_prompt_error` (remove one key → `BlueprintError::Prompt`).
- [ ] **Step 2:** `cargo test -p factory` → fail. **Step 3:** implement. **Step 4:** factory checks pass.
- [ ] **Step 5: Commit** `feat(factory): a workflow can be written as a folder of YAML and prompt files`.

### Task 2: Editing operations, problems and names

**Files:**
- Create: `crates/factory/src/edit.rs`; Modify: `crates/factory/src/lib.rs`

**Interfaces:**
- Consumes: `Blueprint`, `Stage`, `Route`, `Field`, `ForemanJob`, `END`, `Blueprint::parse`, `to_folder`/`from_folder` (Task 1).
- Produces (all pure, `&mut Blueprint` edits in place):
  - `pub fn add_stage(bp: &mut Blueprint, after: Option<&str>) -> String` — name `stage_N` (lowest free N ≥ 1), an agent stage (`worker` = a non-foreman worker name: reuse an existing agent stage's worker, else `"builder"`), prompt empty, one route `to: end`; with `after`, appends a route from `after` to it. Returns the name.
  - `pub fn delete_stage(bp: &mut Blueprint, name: &str) -> Option<String>` — removes the stage and every route to it; if it was the start, moves the start to the first remaining stage of the old `stage_order()` and returns `Some(new_start)` (the notice), else `None`.
  - `pub fn rename_stage(bp: &mut Blueprint, from: &str, to: &str)` — renames the key, `Stage::name`, every route target and the start.
  - `pub enum Worker { Agent, App }`; `pub fn set_worker(bp: &mut Blueprint, stage: &str, w: Worker)` — App: `worker = bp.worker`, clears `agent`, `model`, `effort`, `max_rounds`, sets `does = Some(Deliver)`; Agent: clears `does`, worker as in `add_stage`.
  - `pub fn set_job(bp: &mut Blueprint, stage: &str, job: ForemanJob)` — `WatchCi` makes the routes exactly one `green` and one `red` (keeping existing targets in order, `end` for missing); `Deliver`/`OpenPr` keep only the first route with `when: None`.
  - `pub struct Problem { pub stage: Option<String>, pub text: String }`; `pub struct Problems { pub errors: Vec<Problem>, pub warnings: Vec<Problem> }`.
  - `pub fn problems(bp: &Blueprint, other_names: &[&str]) -> Problems` — errors, in this order: empty name `the workflow needs a name`; name equal to one of `other_names` `another workflow is called ‘<name>’`; then per stage: bad stage name, a route to an unknown stage, no route, the job route rules, `max_rounds` 0, blank model/effort (reuse the exact messages `parse` produces for these, via shared helpers or by matching them); then, only if no editor-side error, `parse` on `to_folder()` for anything left. Warnings: `not reachable from the start` per stage; `no path from the start to the end`; `effort ‘<e>’ is not one of <agent>'s levels` when not in `effort_levels`.
  - `pub fn effort_levels(agent: Option<&str>) -> Vec<&'static str>` — the Global Constraints lists (`None`/`"other"` → the union).
  - `pub fn folder_name(name: &str, existing: &[&str]) -> String` and `pub fn copy_name(name: &str, existing: &[&str]) -> String` — per the spec's rules (Global Constraints copy).
- [ ] **Step 1: Failing tests** in `edit.rs`: `add_stage_names_stage_n_and_links_from_the_selected_stage`; `delete_stage_drops_routes_to_it_and_moves_the_start`; `rename_rewrites_routes_and_start` (Review Focus 1); `worker_switch_clears_fields_the_other_worker_rejects` (Review Focus 5: after Agent→App→Agent the stage parses; after Agent→App, `agent/model/effort/max_rounds` are `None`); `watch_ci_job_gets_green_and_red_routes`; `problems_list_every_error_with_its_stage` (two bad stages → two errors naming each); `name_must_differ_from_every_other_workflow` (Review Focus 3, incl. a built-in name); `unreachable_stage_is_a_warning_not_an_error`; `effort_outside_the_agents_levels_warns`; `effort_levels_per_agent` (exact lists); `folder_and_copy_names` (`"Ready PR (mine)"` → `ready-pr-mine`; existing → `-2`; `copy_name("X", ["X (copy)"])` → `X (copy 2)`).
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** factory checks.
- [ ] **Step 5: Commit** `feat(factory): editing operations and problems for workflows`.

### Task 3: Workflow sources and the store

**Files:**
- Modify: `crates/harness-app/src/workspace/factory.rs` (`load_workflows`), its callers (New Task, construct, wherever `factory.workflows` is refreshed)
- Create: `crates/harness-app/src/workspace/workflow_store.rs` (pure-ish file ops, register in `workspace.rs`)

**Interfaces:**
- Consumes: `WorkflowFolder`, `to_folder`, `from_folder` (Task 1).
- Produces:
  - `pub(crate) enum Origin { Builtin, Folder(PathBuf), Legacy(PathBuf) }` (the folder path / the legacy file's folder).
  - `pub(crate) struct WorkflowSource { pub origin: Origin, pub workflow: Result<Blueprint, String>, pub replaces_builtin: bool, pub label: String }` — `label` = the workflow's name, or for a broken one the folder name (`"blueprint.yaml"` for the legacy file).
  - `pub(crate) fn load_workflows(data_dir: &Path) -> Vec<WorkflowSource>` — built-ins first; user sources in today's order; a user workflow with a built-in's name sets `replaces_builtin` and the built-in's entry is dropped from the list; later same-name user files replace earlier ones as today. Keep today's warning strings available through `pub(crate) fn workflow_warnings(&[WorkflowSource]) -> Vec<String>` and `pub(crate) fn loaded_workflows(&[WorkflowSource]) -> Vec<Blueprint>` so New Task and the start check behave exactly as now.
  - In `workflow_store.rs`:
    - `pub(crate) fn content_hash(folder: &WorkflowFolder) -> u64` (stable, e.g. FNV over sorted entries).
    - `pub(crate) fn read_folder(dir: &Path) -> io::Result<WorkflowFolder>` (the YAML plus every `stages/*.md`).
    - `pub(crate) fn save_folder(dir: &Path, folder: &WorkflowFolder, opened: Option<u64>) -> Result<u64, SaveError>` — `SaveError::ChangedOnDisk` when the current on-disk hash ≠ `opened` (Some) ; writes each prompt via temp+rename, then the YAML via temp+rename, then removes `stages/*.md` not in `folder.prompts`; returns the new hash.
    - `pub(crate) fn duplicate(workflows_dir: &Path, bp: &Blueprint, existing_names: &[&str], existing_folders: &[&str]) -> io::Result<(PathBuf, Blueprint)>` — names the copy `copy_name`, folder `folder_name`, saves it.
    - `pub(crate) fn delete(data_dir: &Path, origin: &Origin, stamp: &str) -> io::Result<PathBuf>` — moves the folder (or the legacy file plus its `stages/`) to `factory/deleted/<folder>-<stamp>/`.
    - `pub(crate) fn save_draft(data_dir, folder_key: &str, &WorkflowFolder)`, `load_draft(..) -> Option<WorkflowFolder>`, `clear_draft(..)` — JSON at `factory/drafts/<folder_key>.json`.
- [ ] **Step 1: Failing tests:** `sources_list_builtins_then_yours_and_broken_ones_with_their_folder`; `a_user_workflow_named_like_a_builtin_replaces_it_and_says_so`; `new_task_still_sees_only_loaded_workflows` (loaded list equals today's for the same files); `save_writes_prompts_then_yaml_and_removes_stale_prompts` (Review Focus 2: simulate a crash by a test-only hook that stops after the prompts — the old YAML still loads with its old prompt files present); `changed_on_disk_is_detected_by_hash` (Review Focus 4); `duplicate_names_the_copy_and_folder`; `delete_moves_into_deleted_with_a_stamp` (and the legacy file case); `drafts_round_trip_and_clear`.
- [ ] **Step 2:** `cd crates/harness-app && cargo test workflow` → fail. **Step 3:** implement; update callers of the old `load_workflows` to the helpers. **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): workflow sources and saving workflows as folders` (no CHANGELOG line).

### Task 4: The Workflows page: list, header, graph, problems

**Files:**
- Create: `crates/harness-app/src/workspace/ui/workflows_view.rs`; Modify: `workspace.rs` (field), `ui/sidebar.rs` (entry), `render.rs` (center when open), `ui/factory_graph.rs` (only if a shared helper is needed)

**Interfaces:**
- Consumes: `load_workflows`, `WorkflowSource`, `Origin` (Task 3); `edit::problems`, `effort_levels` (Task 2); `graph_geometry`, `with_loose_stages`, `paint_edges` and the box rendering of `ui/factory_graph.rs`.
- Produces:
  - `pub(crate) struct WorkflowsView { pub chosen: Option<usize /* index into sources */>, pub selected: Selection, pub editing: Option<Edit> }` with `pub(crate) enum Selection { Workflow, Stage(String) }` and `pub(crate) struct Edit { pub bp: Blueprint, pub opened_hash: Option<u64>, pub dirty: bool, pub folder_key: String }`.
  - Workspace field `workflows_view: Option<WorkflowsView>`; opening it closes the Factory view and vice versa (both are center flags); the global tab shortcuts close it first as they do the Factory view.
  - Sidebar: a `Workflows` row directly under `Factories`, same row style, no count; clicking opens the page.
  - List column: built-ins first with a `built-in` tag; your workflows; broken entries with a warning icon and their error as the row's second line; a shadowing workflow with `replaces the built-in ‘<name>’`.
  - Header: name, `unsaved changes` when `dirty`, `Discard`, `Save` (disabled while `problems().errors` is non-empty or on a built-in), `⋯` menu: `Rename`, `Duplicate`, `Delete` (built-ins and broken entries: `Duplicate` only / `Delete` only per the spec).
  - Graph: the edited workflow (or the built-in) laid out with `with_loose_stages` so unreachable stages show, dashed; no run colours; the selected stage outlined; clicking a box sets `Selection::Stage`, empty space `Selection::Workflow`. `+ Stage` under the graph (your workflows only).
  - Problems list under the graph: errors then warnings, one line each; clicking a line with a stage selects it.
  - Opening one of your workflows loads `read_folder` → `from_folder`; if a draft exists, the draft is shown with `dirty = true`.
- [ ] **Step 1: Failing tests** (pure helpers in `workflows_view.rs`): `list_rows_mark_builtins_broken_and_shadowing`; `save_is_enabled_only_without_errors_on_your_workflow`; `menu_items_per_entry_kind`; `a_draft_opens_as_unsaved`.
- [ ] **Step 2:** fail. **Step 3:** implement (pure helpers first, then rendering). **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): a Workflows page lists, previews and checks factory workflows` (no CHANGELOG line yet).

### Task 5: Editing: the stage and workflow panels, Save, Discard, Duplicate, Rename, Delete

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/workflows_view.rs`; `CHANGELOG.md`

**Interfaces:**
- Consumes: Tasks 2–4.
- Produces:
  - The side panel per the spec's table for `Selection::Stage` (Name, Worker, About, Agent, Model, Effort, Ask me before moving on, Max rounds, Job, Inputs, Outputs, Prompt, Routes with `+ Route` and remove) and for `Selection::Workflow` (Name, Start stage). Read-only on built-ins. Prompt and About use the multi-line `task_input` (New Task's Brief). Effort is a picker over `effort_levels(agent)` plus `Default`; a value not in the list is kept and shown.
  - Every change goes through the Task 2 operations, sets `dirty`, and calls `save_draft`.
  - `Save` → `save_folder(.., opened_hash)`; on `ChangedOnDisk` ask `The file changed on disk since you opened it. Overwrite it?` (Overwrite / Cancel); on success `clear_draft`, reload sources, keep the selection.
  - `Discard` → reload from disk, `clear_draft`.
  - `Duplicate` (any entry) → `duplicate`, reload, choose the copy.
  - `Rename` → edits the name field in the header; saved with Save (folder kept).
  - `Delete` → the spec's question; `delete`, reload, choose nothing.
  - Leaving the page or choosing another workflow with unsaved changes needs no question (the draft keeps them).
  - CHANGELOG `### Added`: `- A Workflows page under Factories edits factory workflows: duplicate a built-in, change its stages, routes, agents and prompts, and save only what the factory can run.`
- [ ] **Step 1: Failing tests** (pure helpers): `editing_a_field_marks_dirty_and_writes_a_draft` (via a pure `apply_edit(&mut Edit, EditOp) -> bool`); `discard_restores_the_saved_workflow`; `changed_on_disk_asks_before_overwriting` (decision helper).
- [ ] **Step 2:** fail. **Step 3:** implement. **Step 4:** app checks.
- [ ] **Step 5: Commit** `feat(app): edit factory workflows in the Workflows page` (with the CHANGELOG line).

### Task 6: Live check (controller-only)

- [ ] **Step 1:** Rebuild the scratch app (isolated `/tmp/oo-lt`, wrapper exe). Open Workflows; check the list (two built-ins, read-only), Duplicate Request to Ready PR, rename the copy, change self_review's effort to `xhigh` and tick its approval, add a stage and delete it, watch the problems list react, Save.
- [ ] **Step 2:** Start a run with the copy from New Task; check the run's snapshot (`<run>/blueprint.yaml`) has the change. Quit and reopen the scratch app mid-edit to see the draft come back.
- [ ] **Step 3:** Record the outcome in the umbrella plan; tear down the scratch app and its tmux server.
- [ ] **Step 4: Commit** `docs(factory): the workflow editor is built; record its live check`.
