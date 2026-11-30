# Factory milestone 3: the planner and the queue — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A big idea is planned into ordered items the owner approves once, then built one after another as a stack of draft PRs in one task's worktree, with a cap of 3 active runs, a queue, holds after a failed item, Restack, and a catch-up-with-base step.

**Architecture:** `crates/factory` gains the `split` key and the `sync_base` job, item runs (parent, index, inherited inputs), the `Split`/`Queued`/`Held` states and the queue decision as pure functions, plus the plan stage in both built-ins. `crates/worktrees` and `crates/forge` gain the git and gh calls (branch from, switch, rebase onto, force-with-lease push, edit PR base). The app runs the chain, the queue and Restack, and the Factory view shows ideas with their items.

**Tech Stack:** Rust, serde, `gh`/`git` through the existing runners, GPUI.

**Spec:** `docs/superpowers/specs/2026-11-27-factory-m3-planner-and-queue-design.md` (binding, incl. "Calls from the builder check"). Conventions: `docs/superpowers/plans/2026-11-27-factory-2b-request-to-ready-pr.md`.

## Global Constraints

- All work on `feat/software-factory`; no new branch, worktree, push or PR.
- `crates/factory`, `crates/forge`, `crates/worktrees` stay `cargo fmt`-clean; never `cargo fmt` in `crates/harness-app`; build/test harness-app from its own directory (`cargo test && cargo clippy --all-targets -- -D warnings`).
- New `Run`/`StageAttempt` fields `#[serde(default)]`; new blueprint keys optional; existing runs, workflows and drafts load unchanged.
- Fixed values: cap `factory_max_active` default `3`; items at most `12`; item branch `<task branch>-<k>` (k from 1); PR body first line `Part <k> of <N> of ‘<idea>’`; notes `the plan has no items`, `the plan has more than 12 items; make it shorter`, `the branch conflicts with <base>: <files>; resolve it and Retry`, `CI did not run on this stacked PR; it runs once the PR below merges`, `stopped by you` (existing).
- Prompt lines fixed by the spec: implement `If the request reports a bug, first write a test that fails because of it, then fix it.` and `Update the docs and the changelog if the repository keeps them.`; self_review `Check that the change does what the original request asked, not only what the spec says.`; with an `item` input, implement and self_review build/review only that item.
- Agents never push; the app pushes. Force pushes only with `--force-with-lease`, only to factory item branches, only from Restack.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; one CHANGELOG `### Added` line in Task 6: `- The factory plans big ideas into a stack of small PRs, built one after another, and queues runs beyond 3 at a time.`
- Subagents never launch the app; the live check is Task 8, controller-only.

## Review Focus

1. **An item that fails** holds every item after it and nothing in other ideas (Task 2 test `a_failed_item_holds_the_rest_of_its_chain_only`).
2. **An app restart mid-chain** (an item running, two queued, one held) rebuilds the same queue order and holds from the run files (Task 5 test `the_queue_rebuilds_from_run_files`).
3. **The tree is not clean** when the next item should start (an agent left changes): the item doesn't start; it fails with a note, nothing is lost (Task 6 test `a_dirty_tree_stops_the_next_item`).
4. **A branch name that already exists** (`feat/x-2` left from an earlier attempt) is reused only if it points at the expected base, else the item fails with a note (Task 4 test `branch_from_refuses_an_unrelated_existing_branch`).
5. **Restack hitting a conflict** at item 2 of 4 leaves items 3 and 4 untouched and the worktree back on the current item's branch with no rebase in progress (Task 7 test `restack_stops_clean_at_a_conflict`).

---

### Task 1: `split` and `sync_base` in workflows and the editor

**Files:** `crates/factory/src/blueprint.rs`, `crates/factory/src/edit.rs`.

**Produces:**
- `Stage.split: Option<String>` (target stage); `ForemanJob::SyncBase` (`"sync_base"`, no outcomes, one route).
- Validation: `split` only on an agent stage with `approval: true` and an `items` output, target an existing agent stage (`BadStageKey` messages: `split needs approval: true`, `split needs an "items" output`, `split target ‘<t>’ is not an agent stage`). Round-trips in `to_yaml`/`to_folder`; serde field defaulted.
- edit.rs: `set_split(bp, stage, Option<&str>)`; `set_job(.., SyncBase)` keeps one plain route; `problems` reports the split rules with the loader's messages (parity test).
- [ ] Tests: `split_is_read_and_validated`, `sync_base_job_round_trips`, `editor_split_messages_equal_the_loaders`. Factory checks. Commit `feat(factory): split and sync_base in workflows`.

### Task 2: Item runs, holds and the new states

**Files:** `crates/factory/src/run.rs`, `crates/factory/src/review.rs`.

**Produces:**
- `RunState::Split { items: u32 }`, `RunState::Queued { since: String }`, `RunState::Held { on: u32 }` (serde tags `split`, `queued`, `held`).
- `Run` fields: `parent: Option<String>`, `item: Option<u32>`, `inherited: BTreeMap<String, String>` (stage name → its outputs as lines, captured at split).
- `begin`: a stage-named input missing from the run's own attempts reads `inherited`; an item run's inputs also get `item` (its text) and `idea` (the idea's request).
- `review::PlanItem { title, goal, done_when, files: Vec<String> }`, `parse_items(&Value) -> Option<Vec<PlanItem>>`, `parse_coverage(&Value) -> Option<Vec<(String, Vec<u32>)>>`, `item_request(&PlanItem) -> String`.
- `Run::split(&mut self, bp, now, new_id: &dyn Fn(u32) -> String) -> Result<Vec<Run>, String>` — on approval of a `split` stage: 0 items → `Err("the plan has no items")`, > 12 → `Err("the plan has more than 12 items; make it shorter")`; else sets `Split { items: N }` and returns N item runs (`parent`, `item`, `inherited` = this run's Done outputs by stage, `request` = `item_request`, `approvals` all false, `blueprint` = same name, state `Queued { since: now }` for item 1 and `Held { on: k-1 }` for the rest, starting stage = the split target; no attempt yet).
- `Run::approve` on a split stage returns a new `Step::Split` instead of routing; the app calls `split`.
- Pure chain rules: `pub fn chain_release(items: &[Run], finished: u32) -> Option<u32>` (the next item to queue after item `finished` completed); `pub fn chain_hold(items: &mut [Run], failed: u32)` (items after `failed` → `Held { on: failed }`); `Run::start_queued(&mut self, bp, now) -> Step` (`Queued` → begin its start stage).
- Stop on an idea: `Run::stop_idea(items: &mut [Run], now)` marks the running item and queued/held ones `Failed { reason: "stopped by you" }`; Retry on a stopped item resumes it and re-holds the ones after it.
- [ ] Tests: `split_creates_items_in_order`, `zero_and_too_many_items_fail`, `items_read_the_ideas_outputs`, `items_start_with_no_approvals`, `a_failed_item_holds_the_rest_of_its_chain_only` (Review Focus 1), `release_queues_the_next_item`, `stopping_an_idea_stops_its_items_and_retry_resumes`, `old_runs_load_without_the_new_fields`, `parse_items_and_coverage`. Factory checks. Commit `feat(factory): ideas split into item runs that hold on failure`.

### Task 3: The plan stage and prompt updates in the built-ins

**Files:** `crates/factory/blueprints/default/blueprint.yaml`, `crates/factory/blueprints/ready-pr/blueprint.yaml`, new `crates/factory/blueprints/default/stages/plan.md`, `implement.md`, ready-pr `self_review.md`; `blueprint.rs` (builtin loader paths).

**Produces:** in both workflows a `plan` agent stage (`approval: true`, `split: implement`, inputs `request, triage, spec`, outputs `items`, `coverage`, `plan_path` with the spec's descriptions, an `about`), spec routes `implement` ("The spec fits one pull request.") and `plan` ("The spec needs several pull requests."); Ready PR gains `sync_base` (`worker: foreman`, `does: sync_base`) between `code_review_fixes`/`self_review` pass and `create_pr` (self_review's pass route → `sync_base` → `create_pr`). The prompt lines from Global Constraints. `plan.md`: build order, each item one reviewable PR that leaves the code working, the coverage rule, commit the plan doc, `items`/`coverage` JSON shapes.
- [ ] Tests: `both_builtins_have_a_plan_stage_that_splits`, `ready_pr_syncs_before_create_pr`, `prompts_carry_the_reading_list_lines`, round trips. Factory checks. Commit `feat(factory): a plan stage in both workflows, and catch-up before the PR`.

### Task 4: Git and gh calls

**Files:** `crates/worktrees/src/git.rs`, `crates/forge/src/lib.rs`, `crates/forge/src/gh.rs`.

**Produces:**
- `GitWorktrees::branch_from(&self, dir, new: &str, from: &str) -> Result<(), GitError>` — creates and switches; an existing `new` is accepted only when it already contains `from`'s head, else `GitError` `branch ‘<new>’ already exists and is not based on ‘<from>’`.
- `GitWorktrees::is_clean(&self, dir) -> Result<bool, GitError>`; `switch(&self, dir, branch)`.
- `GitWorktrees::rebase_onto(&self, dir, onto: &str) -> Result<RebaseOutcome, GitError>` with `RebaseOutcome::{UpToDate, Rebased, Conflict { files: Vec<String> }}`; on conflict it runs `git rebase --abort` before returning.
- `GitWorktrees::push_force_with_lease(&self, dir, remote, branch)`; `fetch(&self, dir, remote)`.
- `Forge::edit_pr_base(&self, repo_dir, pr_url: &str, base: &str) -> Result<(), ForgeError>` (`gh pr edit --base <base> -- <url>`; default trait impl `Unavailable`).
- [ ] Tests with temp git repos: `branch_from_creates_and_switches`, `branch_from_refuses_an_unrelated_existing_branch` (Review Focus 4), `rebase_onto_reports_conflicts_and_aborts`, `rebase_onto_up_to_date`; forge recorded-output test `edit_pr_base_passes_the_url_after_the_separator`. Checks for both crates. Commit `feat(worktrees, forge): branches from, rebase onto, and PR base edits`.

### Task 5: The queue and the cap

**Files:** `crates/harness-app/src/workspace/factory.rs` (or a new `workspace/factory_queue.rs`), the prefs struct, Settings → Factory.

**Produces:**
- Pref `factory_max_active: u32` (`#[serde(default = 3)]`), a Settings → Factory number field.
- `pub(crate) fn queue_next(runs: &[&Run], cap: u32) -> Vec<String>` — run ids to start now: oldest `Queued.since` first, while the count of `Running` runs is below `cap`.
- Every place that starts or resumes a run (New Task start, approve, answer, retry, an item released) goes through the queue: if the cap is full the run becomes `Queued { since: now }`; after any run leaves `Running`, the app calls `queue_next` and starts those runs.
- [ ] Tests: `queue_starts_the_oldest_while_below_the_cap`, `waiting_runs_dont_take_a_slot`, `the_queue_rebuilds_from_run_files` (Review Focus 2). App checks. Commit `feat(app): a cap on active factory runs, with a queue`.

### Task 6: Running a chain

**Files:** `crates/harness-app/src/workspace/factory.rs`, `factory_ci.rs`, `CHANGELOG.md`.

**Produces:**
- `Step::Split` → `Run::split`; each item run saved with a copy of the idea's snapshot; the idea's `Split` state saved; item 1 enters the queue.
- Before an item's first stage starts: `is_clean` (else fail `the worktree has uncommitted changes; commit or discard them and Retry`), then `branch_from(dir, "<task branch>-<k>", <task branch or item k-1's branch>)`.
- PR requests for items: `base` = item k-1's branch (item 1: `None`), body starts with the Global Constraints line and links the PR below and `plan_path`.
- `sync_base` job: `fetch`, `rebase_onto(<item's base branch or origin/<default>>)`; `Conflict` → fail with the fixed note.
- Stacked CI: for item ≥ 2, `ci_decision`'s "CI did not start" outcome becomes a completed watch with outcome `no_ci_stacked`, deliver leaves the PR a draft with the fixed note; item 1 unchanged.
- An item completing → `chain_release` → queue the next; failing/parking → `chain_hold`; the last item completing → the idea `Completed`.
- CHANGELOG line.
- [ ] Tests (pure helpers + temp repos): `split_saves_items_with_snapshots`, `item_branches_stack`, `a_dirty_tree_stops_the_next_item` (Review Focus 3), `item_prs_are_based_on_the_branch_below`, `stacked_items_without_ci_stay_drafts`, `sync_base_conflict_fails_with_files`. App checks. Commit `feat(app): the factory builds a big idea as a stack of PRs`.

### Task 7: The Factory view for ideas, the plan card and Restack

**Files:** `crates/harness-app/src/workspace/factory_board.rs`, `ui/factory_list.rs`, `ui/factory_record.rs`, `ui/factory_view.rs`, `ui/workflows_panel.rs` (split/sync_base controls).

**Produces:**
- Board: idea entries with their items (ordered), item rows `<k> · <title> · <state>`; a `Queued` group with place in line; `Held` shown as `held after item <k>`.
- The plan's approval card: numbered items, a coverage table, uncovered requirements in the warning colour.
- Restack: `pub(crate) fn restack_plan(items: &[ItemBranch]) -> Vec<RestackStep>` (pure: which items to rebase onto what, in order; a merged PR below → onto the default branch and `edit_pr_base`); the button only when no item is Running (tooltip otherwise); runs the steps off-thread, stops at the first conflict with a note naming the files, returns the worktree to the current item's branch.
- Workflows editor: `Split into items starting at` picker on agent stages; `Sync with base` in the Job picker.
- New Task step 2: a split stage's "Ask me before moving on" tick shows checked and disabled (plan's approval is locked on); `start_factory_run` forces `approvals[split stage] = true`. Test `split_stage_approval_is_locked_on`.
- [ ] Tests: `idea_rows_list_items_in_order`, `queued_group_shows_place_in_line`, `coverage_rows_flag_uncovered`, `restack_plan_orders_and_retargets_merged`, `restack_stops_clean_at_a_conflict` (Review Focus 5, temp repos). App checks. Commit `feat(app): ideas, plans and Restack in the Factory view`.

### Task 8: Live check (controller-only, with the owner)

- [ ] Scratch app, sandbox repo: a request that needs about 3 items; approve the plan; watch 3 stacked draft PRs appear in order (bases chained); force item 2 to fail and see item 3 held; Retry item 2; the chain finishes. Check the queue with the cap set to 1. Record the outcome in the umbrella plan; tear down.
