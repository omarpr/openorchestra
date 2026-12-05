# `oo` agent collaboration Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every agent the app launches in a task gets an `oo` command to list agents and tasks, ask another agent and get its reply, and (with the user's approval) spawn a helper agent tab in a chosen task and repo.

**Architecture:** A new headless crate `oo-hub` holds the policy and state (per-agent tokens persisted 0600, requests and their lifecycle, approvals, limits, audit) and serves a localhost HTTP API; it calls into the app through a `HubHost` trait for anything that touches tabs. A new crate `oo-cli` is the command (arg parsing, HTTP client, output), built as a second binary of harness-app like `oo-session` and shipped beside the app. The app starts one hub at launch, mints a token into each agent's launch environment, implements `HubHost` with the existing type-into-agent path, and adds the approval card, helper tabs and an Agent activity view. The old per-task A2A scripts and key file are retired in favour of `oo`.

**Deviation from the spec (ruling):** the spec says the transport is the existing per-task broker, extended. The plan uses one app-wide hub instead: spawns cross tasks and replies must route back across them, agents surviving a restart need an address that doesn't depend on a per-task port, and one token store is simpler to secure. The per-task broker keeps its internals (Task 5). Cost if wrong: Task 1's server could have lived in `a2a-broker`; nothing user-visible changes.

**Tech Stack:** Rust (std HTTP like `a2a-broker/src/http.rs`, serde_json, uuid), GPUI (harness-app), tmux / `oo-session`.

**Spec:** `docs/superpowers/specs/2026-12-04-oo-agent-collaboration-cli-design.md`

## Global Constraints

- Root crates: `cargo test -p oo-hub -p oo-cli -p a2a-broker`, `cargo clippy -p oo-hub -p oo-cli -p a2a-broker --all-targets -- -D warnings`. harness-app is its own workspace: from `crates/harness-app` run `cargo test --bin harness-app` and `cargo clippy --bin harness-app -- -D warnings` (and `--bin oo` once it exists). Never `cargo fmt` in harness-app. CI also builds Windows: no Unix-only API without a `cfg` and a Windows path.
- Hub binds `127.0.0.1` only. One hub per app process, not per task.
- Environment given to each agent launched in a task (not factory stage agents, not plain worktrees): `HARNESS_OO_DIR` (the hub's folder in the app data dir) and `HARNESS_OO_TOKEN`. The hub writes its current address to `<HARNESS_OO_DIR>/hub.json` on start; `oo` reads it there, so a restarted app on a new port still works.
- Tokens: random (uuid v4 or 32 random bytes hex), bound to `(task_id, worktree_id, tab_id)` and a role (`agent` | `helper{of: tab_id}`); persisted in `<HARNESS_OO_DIR>/tokens.json` with mode 0600 (dir 0700) on Unix; revoked when the tab closes, or its task is archived or deleted. Compared in constant time. On Windows the file sits in the user's profile (private by default); no extra ACL work.
- What a token may do: list its own task's agents; list active tasks (name, slug, repos); ask agents in its own task; reply to requests addressed to it; request a spawn into any active task; receive replies from helpers it spawned anywhere. Nothing else.
- Spawn policy: helpers can't spawn; max 3 live helpers per target task (counted where they run); a spawn into the caller's own task may be auto-allowed by "Always allow for this task" (lives as long as the task); a spawn into another task always asks; helpers launch with the user's configured command for that agent kind, no unattended flags, no extra args.
- Ask: delivered by typing into the target agent tab (tmux / `oo-session`; Mac/Linux without tmux → `oo` errors "Agent collaboration needs tmux"). The reply is always typed into the asker's terminal. `oo ask`/`oo spawn`/`oo wait` block at most 90 s, then print the request id and `the reply will be typed into your terminal`. Unanswered requests expire after 30 min (`--timeout <minutes>`). If the target goes Idle without replying, after a 2-minute grace the asker gets `<agent> went idle without replying` typed in.
- Addressing: an agent is an agent tab. A repo's agent is addressed by repo name (routes to the member's active agent tab, else most recent live one); a helper by its label. A repo with no agent running: the message is queued and delivered when an agent opens there; the asker is told `queued until an agent opens in <repo>`.
- Message framing typed into an agent (one line, newlines flattened): `[oo] from <sender> (<task>): <text> — reply with: oo reply <id> "<answer>"`; replies: `[oo] reply from <sender> to <id>: <text>`. Text from another agent is never presented as the user's instruction.
- Helpers can edit. A helper's opening prompt is: `You are a helper agent for <caller> in task <task>, working in <folder>. Another agent is working in this folder too: change only what you are asked to. When done, answer with: oo reply <id> "<answer>". Request: <text>`. When the helper starts, the caller gets `[oo] <label> (<kind>) joined <task>/<repo> and shares the folder; reply comes to this terminal` typed in.
- Exit codes: 0 ok; 2 usage; 3 refused (policy/denied/cap); 4 timed out waiting (still pending, id printed); 5 not available (no identity, hub down, no tmux); 1 other failure. `--json` on every command prints one JSON object.
- Every hub action appends to `<data>/tasks/<slug>/a2a/audit.jsonl` (the task the action belongs to) using `a2a_broker::audit` shapes or a compatible `{"ts","kind","oo_task_id",...}` line.
- Each user-visible commit adds one line under `## Unreleased` in `CHANGELOG.md`.
- Implementers never commit, never change git state, never dispatch subagents, never start the app, never touch the user's tmux server or `~/.openorchestra`.

## Review Focus

1. A token from task A can't list, ask or reply in task B; it can only request a spawn there and receive its own helper's reply. Test in Task 1.
2. App restart: a token minted before the restart still works after the hub reloads `tokens.json`; a closed tab's token is refused. Tests in Task 1 (reload) and Task 3 (revoke on tab close).
3. A helper calling spawn is refused (exit 3); a 4th live helper in one task is refused; a cross-task spawn asks even when "Always allow for this task" is on for the caller's task. Tests in Task 1.
4. Asking a repo with no agent running queues and delivers when an agent opens; the asker gets the queued notice. Test in Task 3.
5. A reply arriving after `oo ask` returned at 90 s is typed into the asker's terminal, and `oo wait <id>` also gets it. Tests in Task 1 (request lifecycle) and Task 2 (CLI exit code 4 + `wait`).

---

### Task 1: `oo-hub` — tokens, requests, policy, HTTP

**Files:** Create `crates/oo-hub/{Cargo.toml,src/lib.rs,src/tokens.rs,src/requests.rs,src/policy.rs,src/http.rs}` and `crates/oo-hub/tests/hub.rs`; add to root `Cargo.toml` members.

**Interfaces — Produces:**
- `pub struct Identity { pub task_id: String, pub worktree_id: String, pub tab_id: String, pub role: Role }`, `pub enum Role { Agent, Helper { of_tab: String, of_task: String } }`.
- `pub struct TokenStore` — `load(dir: &Path) -> io::Result<Self>`, `mint(&mut self, id: Identity) -> io::Result<String>` (persists), `revoke_tab(&mut self, tab_id: &str)`, `revoke_task(&mut self, task_id: &str)`, `resolve(&self, token: &str) -> Option<&Identity>`.
- `pub trait HubHost: Send + Sync` — `agents(&self, task_id: &str) -> Vec<AgentInfo>`; `tasks(&self) -> Vec<TaskInfo>`; `deliver(&self, to: &Target, line: &str) -> Delivery` (`Delivered | Queued | Unavailable(String)`); `request_spawn(&self, req: &SpawnRequest)` (app shows the card; answers via `Hub::answer_spawn`); `open_helper(&self, req: &SpawnRequest, helper_tab_id: &str) -> Result<(), String>`; `live_helpers(&self, task_id: &str) -> usize`; `agent_idle(&self, tab_id: &str) -> bool`.
- `AgentInfo { name, kind, repo, tab_id, worktree_id, busy: bool, helper_of: Option<String> }`, `TaskInfo { name, slug, task_id, repos: Vec<String> }`, `Target { task_id, worktree_id, tab_id: Option<String> }`, `SpawnRequest { id, from: Identity, kind, task_id, worktree_id, label, message }`.
- `pub struct Hub` — `start(dir: &Path, data_dir: &Path, host: Arc<dyn HubHost>) -> io::Result<HubHandle>` (binds 127.0.0.1:0, writes `hub.json {"url":…}`), `mint`, `revoke_tab`, `revoke_task`, `answer_spawn(id, SpawnAnswer::{AllowOnce, AlwaysForTask, Deny})`, `tick()` (expiry + idle checks; app calls it ~every 5 s), `always_allowed(task_id) -> bool`.
- HTTP (all POST JSON, `Authorization: Bearer <token>`): `/v1/agents`, `/v1/tasks`, `/v1/ask {to, text, timeout_min}`, `/v1/reply {id, text}`, `/v1/spawn {kind, task?, repo?, label?, text, timeout_min}`, `/v1/wait {id}` — ask/spawn/wait long-poll up to 90 s and return `{id, state, reply?}`; states `pending | queued | awaiting_approval | answered | idle_no_reply | denied | expired`.

- [ ] **Step 1: Failing tests** in `tests/hub.rs` with a fake `HubHost`: `token_is_scoped_to_its_task` (Focus 1), `tokens_survive_reload_and_file_is_0600` (Unix: mode check; Focus 2), `revoked_tab_token_is_refused`, `ask_returns_reply_within_wait_and_types_it_into_asker`, `late_reply_is_typed_into_asker_and_wait_returns_it` (Focus 5), `ask_to_repo_without_agent_is_queued`, `idle_without_reply_tells_asker_after_grace`, `unanswered_ask_expires`, `helper_cannot_spawn`, `fourth_helper_is_refused`, `cross_task_spawn_always_asks`, `always_allow_covers_own_task_only` (Focus 3), `denied_spawn_reports_denied`, `every_action_is_audited`, `http_binds_loopback_only`.
- [ ] **Step 2:** `cargo test -p oo-hub` — fail.
- [ ] **Step 3: Implement.** Time is injectable (a `Clock` or explicit `now` in `tick`) so expiry/grace tests don't sleep.
- [ ] **Step 4:** tests + clippy pass.

### Task 2: the `oo` command and shipping it

**Files:** Create `crates/oo-cli/{Cargo.toml,src/lib.rs,tests/cli.rs}` (root member), `crates/harness-app/src/bin/oo.rs` (thin `fn main() { std::process::exit(oo_cli::run(std::env::args_os(), &mut std::io::stdout(), &mut std::io::stderr())) }`), harness-app `Cargo.toml` dependency on `oo-cli`; packaging: `script/run-dev.sh`, `script/package-mac.sh`, `script/windows/make.ps1` (copy `oo`/`oo.exe` next to the app binary, like `oo-session.exe`), Linux bundle if one exists.

**Interfaces — Consumes:** Task 1's HTTP API and `hub.json`. **Produces:** `pub fn run(args, out, err) -> i32`; `oo agents|tasks|ask <agent> <text>|reply <id> <text>|spawn <kind> <text> [--task] [--repo] [--label]|wait <id>`, `--json`, `--timeout <minutes>`, `--help` on each (help text is what agents read: say what each does, that replies are typed into your terminal, and that spawn needs the user's approval).

- [ ] **Step 1: Failing tests** against a stub HTTP server: `no_identity_is_exit_5_with_message`, `ask_prints_reply_when_answered`, `ask_pending_after_wait_is_exit_4_with_id_and_notice` (Focus 5), `refused_is_exit_3`, `json_output_is_one_object`, `reads_url_from_hub_json`, `usage_errors_are_exit_2`.
- [ ] **Step 2–4:** fail → implement (blocking HTTP with std, or `ureq` if the root workspace already uses an HTTP client — check before adding a dependency) → pass; also `cargo build --bin oo` from `crates/harness-app`.
- [ ] **Step 5:** Packaging copies `oo` beside the app binary in all three scripts; agents' PATH gets that folder (Task 3 sets it). CHANGELOG `### Added`: `- Agents can work together: an \`oo\` command in every task agent lists agents, asks one and gets its reply, and asks you to let a helper agent join any task as a new tab.`

### Task 3: the app hosts the hub and delivers messages

**Files:** Create `crates/harness-app/src/workspace/oo_hub.rs` (HubHost impl, start, tick); modify `workspace.rs`/`construct.rs` (hub handle), `state.rs` (launch env: `HARNESS_OO_DIR`, `HARNESS_OO_TOKEN`, PATH prepend of the app binary's folder — next to where `HARNESS_A2A_*` are set ~200-245), tab close / `lifecycle.rs` archive+delete (revoke), `a2a.rs` (start brokers for any task only if still needed; queued delivery reuses `a2a_pending_inject`/`flush_a2a_inbox_for_pane` or an equivalent per-pane queue).

**Interfaces — Consumes:** Task 1 (`Hub`, `HubHost`), the type-into-agent path (`state::tmux_agent_alive` + `tmux::send_keys`, `oo-session` on Windows; see `send_pr_news`/`send_target` in `state/pr_news.rs` and `type_into_stage` in `factory.rs`). **Produces:** `pub(crate) fn oo_hub(&self) -> Option<&oo_hub::HubHandle>`; `HarnessHost` implementing `HubHost` with off-UI-thread calls marshalled to the UI thread (hub threads must not touch GPUI entities directly — use a channel + `cx.spawn` polling like the PR watcher).

- [ ] **Step 1: Failing tests** (pure helpers): `agent_names_route_repo_to_active_tab_else_latest_live`, `queued_message_flushes_when_agent_opens` (Focus 4), `inject_line_is_one_line_and_framed` (exact framing from Global Constraints), `launch_env_has_oo_vars_for_task_agents_only` (not factory stage agents, not plain worktrees), `closing_a_tab_revokes_its_token` (Focus 2).
- [ ] **Step 2–4:** fail → implement → app tests + clippy pass. CHANGELOG: covered by Task 2's line.

### Task 4: spawn approval, helper tabs, activity view

**Files:** Create `crates/harness-app/src/workspace/ui/spawn_card.rs`, `crates/harness-app/src/workspace/ui/agent_activity.rs`; modify the sidebar task row (card trigger, like `ui/pr_news.rs`), `notifier.rs` (notification naming the request), tab model (`state/tabs.rs`: helper marker `helper_of: Option<(task_id, tab_id)>` + label, persisted with panes so it survives restart), the agent-tab launch path (open a tab of a given kind in a given task member without switching the user's view).

**Interfaces — Consumes:** `Hub::answer_spawn`, `HubHost::open_helper`, `live_helpers`. **Produces:** card copy — title `<caller> wants a helper`, body `<kind> in <task> · <repo>: "<message>"`, buttons `Allow once`, `Always allow for this task` (only when target task == caller's task), `Deny`; helper tab title `<label>` with a small "helper of <caller>" subtitle/tooltip; Agent activity view (task menu → `Agent activity`) listing audit lines newest first: time, who → whom, kind, message preview, outcome.

- [ ] **Step 1: Failing tests** (pure helpers): `card_offers_always_allow_only_for_own_task`, `helper_label_defaults_to_kind_helper`, `helper_marker_round_trips_through_panes_json`, `activity_rows_from_audit_newest_first`.
- [ ] **Step 2–4:** fail → implement → pass. CHANGELOG: covered by Task 2's line.

### Task 5: retire the old scripts; docs

**Files:** Modify `crates/harness-app/src/workspace/a2a.rs` (stop writing `delegate.sh`/`complete.sh`/`status.sh`/`reject.sh`/`mcp-tools.json`; `format_a2a_inject` hints use `oo reply`), `crates/a2a-broker` (endpoints authenticate with hub tokens via a `TokenCheck` callback instead of the per-task key; agent cards stop publishing a key; `credentials.rs` key no longer created — existing `credentials.json` files are deleted on broker start), the agent context writer (`agent-context.md` documents `oo agents|ask|reply|spawn|wait` instead of the scripts), `README.md` (one bullet under features), `site/index.html` (one sentence where multi-repo agents/A2A are described), `CONTRIBUTING.md` if it documents the scripts.

- [ ] **Step 1: Failing tests:** `broker_rejects_old_task_key_and_accepts_hub_token`, `no_helper_scripts_are_written`, `agent_context_documents_oo`, `existing_credentials_file_is_removed`.
- [ ] **Step 2–4:** fail → implement → root + app tests and clippy pass; the site still parses.
