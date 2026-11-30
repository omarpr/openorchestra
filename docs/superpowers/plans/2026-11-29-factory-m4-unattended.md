# Factory milestone 4: running unattended — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A night of factory runs ends with every run either finished or parked with a specific, visible reason, while the rest of the queue keeps moving. The pieces:
- a per-workflow permission level;
- detection of logins, usage limits and prompts;
- waiting out a usage limit and continuing in the same agent;
- an agent stage that resolves rebase conflicts;
- keep-awake, a morning summary, and deadlines on network calls.

**Architecture:**
- `crates/factory` gains the `permissions` key, the `Limited` run state and the `conflict` route with the `resolve_conflicts` stage.
- `crates/agent-runtime` gains each agent kind's unattended flags.
- The app gains:
  - a screen-text table and reset-time parser, as pure functions;
  - pre-accepting trust for `unattended` runs;
  - detection in the tick;
  - the limit wait and the queue hold;
  - the conflict hand-off;
  - keep-awake and the summary.

**Tech Stack:** Rust, serde, chrono (already used for timestamps), GPUI.

**Spec:** `docs/superpowers/specs/2026-11-29-factory-m4-unattended-design.md` (binding).

## Global Constraints

- **Branch:** all work on `feat/software-factory`; no new branch, worktree, push or PR.
- **Formatting and checks:**
  - `crates/factory`, `crates/worktrees`, `crates/forge`, `crates/agent-runtime` and `crates/os-compat` stay `cargo fmt`-clean. os-compat already has 9 fmt diffs in HEAD; add none.
  - Never run `cargo fmt` in `crates/harness-app`.
  - Build and test harness-app from its own directory: `cargo test && cargo clippy --all-targets -- -D warnings`.
  - No `cfg!(windows…)` outside platform.rs.
- **Compatibility:** new fields get `#[serde(default)]`; new blueprint keys are optional. Existing runs, workflows and drafts load unchanged. `permissions` defaults to `guarded`.
- **Fixed copy (verbatim):**
  - `<Agent> isn't signed in on this Mac; sign in in its tab, then Retry`
  - `<stage> stopped to ask for permission: <first line of the prompt>`
  - `<stage> is waiting on something openOrchestra doesn't recognise; check its tab`
  - `Needs you · <agent> is still at its usage limit`
  - `couldn't type into the <stage> tab (<error>); open it and Retry`
  - the editor warning `Agents run any command on this Mac without asking, and each run's folder is trusted automatically.`
  - the Settings toggle `Keep this Mac awake while factory runs are pending`
  - the summary `Since <time>: <n> done · <n> needs you · <n> waiting on limit (until <time>) · <n> running`
- **Fixed values:**
  - quiet-running threshold: 10 minutes;
  - unknown-waiting park: 10 minutes;
  - limit with no reset time: wait 60 minutes;
  - slack after the reset: 1 minute;
  - limit again within 10 minutes of the continue: wait once more; a third limit in a row parks the run;
  - `resolve_conflicts` max rounds: 2;
  - deadlines: push 300 s, fetch 60 s, `gh` 60 s.
- **Pre-accepting** happens only under `unattended`:
  - write the agents' config by read, change the keys, write a temp file, rename;
  - if the file won't parse, skip the write.
- **Agents never push.** Only Restack force-pushes. Restack's conflict behaviour is unchanged.
- **Commits** end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. There is one CHANGELOG `### Added` line, in Task 6: `- Factory runs keep going overnight: unattended workflows, waits for usage limits, agent-resolved rebase conflicts and a morning summary.`
- **Subagents never launch the app.** The live check is Task 7, and only the controller runs it.

## Review Focus

1. **A screen text appears while the agent is still working**, for example a limit message quoted in its own output. The run must not park (Task 3 test `a_working_agent_is_never_parked_by_its_screen`).
2. **The app restarts during a limit wait whose reset has passed.** The first tick continues it, or opens a fresh attempt if the tab is gone (Task 4 test `a_limit_past_its_reset_continues_after_a_restart`).
3. **The owner's own config can't be parsed** (Claude's `~/.claude.json`, Codex's config). Pre-accepting must not touch it, and the run parks on the prompt instead (Task 2 test `a_config_that_wont_parse_is_left_alone`).
4. **Two runs on the same agent:** one is limited or not signed in. The other stays queued until the hold ends, while a run on another agent starts (Task 4 test `a_limited_agent_holds_its_queued_runs_only`).
5. **A workflow copied before this change** meets a conflict. It keeps today's abort-and-fail behaviour (Task 5 test `a_workflow_without_a_conflict_route_still_aborts`).

---

### Task 1: The `permissions` key, the `Limited` state and the conflict stage in the factory crate

**Files:** `crates/factory/src/blueprint.rs`, `crates/factory/src/run.rs`, `crates/factory/src/edit.rs`, `crates/factory/blueprints/ready-pr/blueprint.yaml`, new `crates/factory/blueprints/ready-pr/stages/resolve_conflicts.md`.

**Produces:**
- **The permission level:**
  - `pub enum Permissions { Guarded, Unattended }`, serialized as `"guarded"` / `"unattended"`, default `Guarded`.
  - `Blueprint.permissions: Permissions`, which round-trips in YAML and folders.
  - An edit operation `EditOp::SetPermissions(Permissions)`.
- **The limit wait:**
  - `RunState::Limited { stage: String, agent: String, until: String }`, where `until` is an RFC 3339 stamp.
  - `Run.limit_streak: u32` (serde default).
  - `pub fn limited(&mut self, agent: &str, until: &str, now: &str) -> Step` (the state becomes `Limited`, giving `Park`).
  - `pub fn continue_after_limit(&mut self, now: &str) -> Step` (`Running`, giving `Park`).
  - `pub fn limit_again(&self, now: &str) -> bool`: true when the last continue was under 10 minutes ago.
  - `limit_streak` counts consecutive limits and resets when a result arrives.
- **Existing predicates:**
  - `counts_toward_cap()` is false for `Limited`.
  - `is_active()` is true for `Limited`.
- **Request to Ready PR:**
  - `sync_base` routes: the single next route plus `conflict` (`when: The rebase stopped on a conflict.`) to `resolve_conflicts`.
  - `resolve_conflicts` is an agent stage (task's agent, `max_rounds: 2`, no approval) whose route goes back to `sync_base`.
  - `ForemanJob::SyncBase` allows the optional `conflict` outcome.
- **The `resolve_conflicts.md` prompt says, in order:**
  1. resolve each conflict keeping both sides' intent;
  2. run the repository's checks;
  3. `git add` and `git rebase --continue` until the rebase is done;
  4. never push;
  5. if it can't finish, `git rebase --abort` and fail with the reason;
  6. write the result.

**Tests:**
- `permissions_default_to_guarded`
- `permissions_round_trip`
- `limited_is_waiting_not_active_for_the_cap`
- `limit_streak_counts_and_resets`
- `ready_pr_routes_a_conflict_to_resolve_conflicts_and_back`
- `request_to_pr_is_unchanged`
- `old_runs_and_workflows_load_unchanged`

Run the factory checks. Commit: `feat(factory): a permission level per workflow, a usage-limit wait, and a conflict stage`.

### Task 2: Unattended launch flags and pre-accepting trust

**Files:** `crates/agent-runtime/src/{lib,claude_code,codex,grok,pi,opencode,kimi}.rs`, new `crates/harness-app/src/workspace/factory_trust.rs`, `crates/harness-app/src/workspace/factory.rs` (`stage_flags`, `workflow_refusal`, the launch), `workspace/state.rs` (`AgentLaunchPrep`).

**Produces:**
- **Unattended flags:**
  - `pub fn unattended_args(kind: &AgentKind) -> Option<Vec<String>>` in agent-runtime.
  - Claude Code gets `--permission-mode bypassPermissions`, or `--dangerously-skip-permissions` if `claude --help` lists only that one. Check it and say which in the report.
  - Codex gets `--sandbox workspace-write --ask-for-approval never`.
  - For the others, check each CLI's `--help` and record the result in the report. `None` means the kind has no unattended mode.
- **Launch:** a factory stage of an `unattended` run launches with `unattended_args` in place of the kind's default permission args. Every other tab is unchanged.
- **Refusal:** `workflow_refusal` refuses an `unattended` workflow whose stage agent has `None`, with `<stage> needs <agent>, which can't run unattended`.
- **The Codex git dir:**
  - First write an e2e test, `codex_unattended_can_commit_in_a_linked_worktree`. It's ignored unless `codex` is installed, and runs a real `codex exec` commit.
  - If the commit fails, add the repo's `--git-common-dir` as a writable root, `-c sandbox_workspace_write.writable_roots=[...]`, or whatever the installed Codex takes, and say which.
- **`factory_trust.rs`:**
  - `pub(crate) fn trust_worktree(kind: &AgentKind, home: &Path, worktree: &Path) -> Result<bool, String>`.
  - Claude Code: in `~/.claude.json`, set `projects[<worktree>].hasTrustDialogAccepted = true`, and accept the bypass warning once (find the key Claude writes, e.g. `bypassPermissionsModeAccepted`, by checking a real config). Codex: in `~/.codex/config.toml`, add `[projects."<worktree>"] trust_level = "trusted"`.
  - Each write is safe: read, change only those keys, write a temp file, rename. An unparsable file is left alone and the function returns `Ok(false)`.
  - It's called before a stage agent launches, and only under `unattended`.

**Tests:**
- `unattended_args_per_agent`
- `unattended_workflow_refuses_an_agent_without_a_mode`
- `guarded_stage_keeps_todays_flags`
- `trust_worktree_adds_only_its_keys` (both formats; the other keys stay byte-identical)
- `a_config_that_wont_parse_is_left_alone` (Review Focus 3)
- `guarded_runs_never_write_agent_config`

Run the crate checks and the app checks. Commit: `feat(app): unattended workflows launch without prompts and pre-trust their folders`.

### Task 3: Why an agent stopped

**Files:** new `crates/harness-app/src/workspace/factory_screen.rs`, `workspace/factory.rs` (`tick_decision`, `factory_tick_run`, load and adopt), `notifier.rs` (reused).

**Produces:**
- **The cause:** `pub(crate) enum StopCause { Login, Limit { until: Option<chrono::DateTime<Utc>> }, Permission { line: String }, Trust, Unknown }`.
- **The table:** `pub(crate) fn screen_cause(kind: &AgentKind, screen: &str, now: DateTime<Utc>) -> Option<StopCause>`, one table per kind.
  - The starting texts are the spec's: Claude "Login expired", "Please run /login", "hit your limit", the "Allow" menu, and "Do you trust"; Codex "Sign in with ChatGPT" and "Welcome to Codex".
  - Each entry gets a test using real recorded text.
- **The reset time:** `pub(crate) fn parse_reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>>`. It handles "resets 10:20am (America/New_York)", "resets 10:20am", "in 3 hours", and "in 45 minutes". A time of day already past means tomorrow.
- **When to read** (tick): the agent's signal is waiting, idle, or never reported, or it's running with no hook activity and no screen change for 10 minutes. Read the tab's visible text from the app's terminal model.
- **What to do with a cause:**
  - `Login`: park with the Login copy, notify, and hold the agent (Task 4).
  - `Limit`: `Run::limited` (Task 4).
  - `Permission` / `Trust`: park with the Permission copy and notify.
  - `Unknown`, or no match while waiting or quiet: park after 10 minutes with the unknown-waiting copy.
  - No match while idle: today's nudge-then-park.
- **Never type into a waiting agent:** a nudge is sent only when the agent is idle.
- **Restart:** an adopted stage whose agent is on a prompt or login screen is parked with that cause, not as "exited".

**Tests:**
- One test per table entry, plus `parse_reset_forms`.
- `a_working_agent_is_never_parked_by_its_screen` (Review Focus 1)
- `a_quiet_running_agent_is_read_after_ten_minutes`
- `a_waiting_agent_is_never_nudged`
- `an_unknown_waiting_screen_parks_after_ten_minutes`
- `a_login_screen_on_reload_is_not_exited`

Run the app checks. Commit: `feat(app): the factory tells a login, a usage limit and a prompt apart`.

### Task 4: Waiting out a limit, and holding an agent's queue

**Files:** `workspace/factory.rs`, `workspace/factory_queue.rs`, `workspace/factory_board.rs`, `workspace/ui/factory_list.rs`, `workspace/ui/factory_view.rs`.

**Produces:**
- **The hold:** `pub(crate) fn held_agents(runs: &[&Run], bp_of: impl Fn(&Run) -> Option<&Blueprint>) -> HashSet<String>`: the agents with a `Limited` run or a login park. `queue_next` skips queued runs whose next stage's agent is in that set. The hold ends when that run is running, retried or stopped.
- **The tick at `until` + 1 minute:**
  - read the screen;
  - if it shows a limit menu, pick its wait or continue option (by its number on screen);
  - otherwise type `continue` as a nudge does;
  - then `continue_after_limit`.
  - If the tab is gone, open a fresh attempt.
- **Limit again:** if `limit_again` holds, wait for the new reset. On the third limit in a row, park with the limit copy.
- **Without a reset time,** wait 60 minutes.
- **The Factory view:**
  - a "Waiting on limit" group, with "until <time>" on each row;
  - the run header offers "Continue now", which runs the same path at once.

**Tests:**
- `a_limited_agent_holds_its_queued_runs_only` (Review Focus 4)
- `a_login_park_holds_its_agent_too`
- `continue_at_the_reset_types_continue`
- `a_limit_menu_picks_the_wait_option`
- `a_third_limit_in_a_row_parks`
- `a_limit_past_its_reset_continues_after_a_restart` (Review Focus 2)
- `waiting_on_limit_group_shows_until`

Run the app checks. Commit: `feat(app): factory runs wait out a usage limit and hold that agent's queue`.

### Task 5: The conflict hand-off

**Files:** `workspace/factory.rs` (`sync_base`, `run_factory_sync_base`, the stage inputs), `crates/worktrees/src/git.rs` (a rebase that stops on a conflict without aborting).

**Produces:**
- **In git:** `GitWorktrees::rebase_onto_keep_conflict(...) -> RebaseOutcome`. This is the same as today's rebase, but it leaves the rebase stopped on a conflict.
- **In sync_base:**
  - When the run's workflow has a `conflict` route on `sync_base`, a conflict leaves the rebase stopped and finishes the job on the `conflict` route.
  - The outputs are `base`, `files` (a list) and `rebase_in_progress: true`.
  - Otherwise it keeps today's abort and fail.
- **`resolve_conflicts`:**
  - Its inputs carry those outputs.
  - Its tab starts with the worktree mid-rebase. The dirty-tree check before an item doesn't apply to it.
  - After it, `sync_base` runs again and finds the branch up to date.
  - The item's cut point is set to the base, as today.
  - A `resolve_conflicts` failure fails the run. The worktree must have no rebase in progress; if the agent left one, the app aborts it.

**Tests:**
- `a_conflict_routes_to_resolve_conflicts_with_the_rebase_stopped`
- `after_resolve_conflicts_sync_base_finds_it_up_to_date`
- `a_workflow_without_a_conflict_route_still_aborts` (Review Focus 5)
- `a_failed_resolve_leaves_no_rebase_in_progress`

Use temp repos with a bare origin. Run the app checks and the worktrees checks. Commit: `feat(app): an agent resolves a run's rebase conflicts`.

### Task 6: Keep-awake, the morning summary, deadlines, a failed send, and the editor control

**Files:** `workspace/remote.rs` (share the keep-awake holder), `workspace/factory.rs`, `workspace/prefs.rs`, `workspace/ui/settings.rs`, `workspace/ui/factory_view.rs`, `workspace/factory_board.rs`, `workspace/ui/workflows_panel.rs`, `workspace/workflow_edit.rs`, `workspace/ui/new_task.rs`, `CHANGELOG.md`.

**Produces:**
- **Keep-awake:**
  - `pub(crate) fn factory_wants_awake(runs) -> bool`: any run is `Running`, `Queued` or `Limited`.
  - One shared holder serves both phone sharing and the factory, so either can keep the Mac awake.
  - The pref `factory_keep_awake: bool`, default true, behind the Settings toggle copy.
- **The summary:** `pub(crate) fn morning_summary(runs, since: DateTime) -> Summary`, rendered with the summary copy. `prefs.factory_last_seen` is updated when the Factory view closes or loses focus. Each count links to its group.
- **Deadlines:** the push before the CI watch, create_pr's push, and every `gh` call the factory makes outside Restack run through `DeadlineRunner`. Pushes get 300 s, `gh` 60 s. A timeout fails the stage with a note naming the step.
- **A failed send:** a nudge, correction or continue whose send fails is retried on the next tick. On a second failure, park with the send copy.
- **The editor:**
  - A "Permissions" control (`Guarded` / `Unattended`) with the warning copy on `Unattended`.
  - New Task step 2 shows the chosen workflow's level.
  - The run record's header shows it too.
- **The CHANGELOG line.**

**Tests:**
- `keep_awake_follows_pending_runs`
- `phone_sharing_and_factory_share_keep_awake`
- `morning_summary_counts_since_last_seen`
- `a_push_past_its_deadline_fails_the_stage`
- `a_gh_call_past_its_deadline_fails_the_stage`
- `a_failed_send_is_retried_then_parked`
- `permissions_control_sets_the_workflow_level`

Run the app checks. Commit: `feat(app): keep-awake, a morning summary and deadlines for unattended factory runs`.

### Task 7: Live check (controller-only, with the owner)

Run this in the scratch app on the sandbox repo:
1. Use an `unattended` copy of Request to Ready PR and queue three requests.
2. Make `main` conflict with one of them before it reaches `sync_base`, so `resolve_conflicts` resolves it.
3. Force a usage limit. With a real limit if one comes; otherwise use a test-only fake agent whose screen shows the limit text, behind a debug flag the build already has, or an `#[ignore]` integration test.
4. Quit and relaunch the app mid-queue.
5. Check that the morning summary matches what happened, and that keep-awake held then let go.

Record the results in the umbrella plan's milestone 4 entry.
