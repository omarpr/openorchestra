# Plan: More review agents, Antigravity first (OO-7)

Spec: [docs/specs/antigravity-review-agent.md](../specs/antigravity-review-agent.md).

Four pull requests, in build order. Each one builds on the ones before it
and leaves the app building, tested and working on its own. The cut follows
the spec's Delivery section.

## One change from the spec's PR 1

The spec's PR 1 validation asks for two things at once:

- `stage_opener` returns the whole table (Muse, OpenCode and a `Typed`
  Kimi opener);
- a test that pins `factory_supported(k) == stage_opener(k, _).is_some()`
  for every kind.

`factory_supported` gains Muse and OpenCode only in item 3 and Kimi only in
item 4, so both cannot hold in item 1. Turning Kimi on early is not an
option: a `Typed` stage with no typing step would never get its turn.

So `stage_opener` grows one item at a time, in step with
`factory_supported`:

- item 1: Claude Code, Codex and pi (`--`) and Antigravity (`-i`);
- item 3: Muse (`--`) and OpenCode (`--prompt`);
- item 4: Kimi (`Typed`).

The same goes for `context_rides_opener` for Kimi (item 4). The drift test
lands in item 1 and stays true after every item. The `stage_opener`
validation row is therefore covered by items 1, 3 and 4.

## Notes for the implementer

- **Line numbers.** The spec's line numbers are stale. This plan names
  functions and tests instead.
- **Callers of `FirstTurn::apply`.** Its callers are
  `workspace/state.rs` (`resolve`, and the `stage_turn` tests). Item 1
  gives it the kind.
- **Callers of `ReviewFollowup::apply`.** It is called from
  `review_overview.rs` and from `FirstTurn::apply`. Item 2 gives it the
  kind.
- **The flag rename touches the resume path.**
  `task_context::ANTIGRAVITY_PROMPT_FLAG` is also used by
  `without_task_context` in `agent-runtime/src/lib.rs`, which
  `continue_args` uses to drop the context opener on a continue. Item 1's
  rename to `antigravity::PROMPT_FLAG` updates it too.
- **The editor keeps unknown values.** The workflow editor's Agent picker
  already keeps a file's own value when it is not in `AGENT_CHOICES`
  (`workflows_panel.rs`). So item 1 can let the parser accept `muse`,
  `opencode` and `kimi` before the editor offers them. Item 1 adds all four
  `agent_label`s so such a file reads "Muse" rather than `muse`. Until
  items 3 and 4 land, a workflow naming them is refused at start with
  "… which the factory cannot run yet".
- **House rules.** Follow `CLAUDE.md` and the project memory:
  - build and test `harness-app` from its own directory;
  - no `cargo fmt` on `harness-app`;
  - add a CHANGELOG Unreleased line per PR;
  - app text has no em-dashes and no Oxford commas.

## Items

### 1. Shared stage launch and Antigravity in the factory

**Goal.** The factory can drive Antigravity, both as the Review agent and
as a task's own Run as factory agent. A stage now launches through a
per-kind opener instead of a fixed `-- <prompt>`, with one opener and
per-launch agy folder trust.

**Changes**

- *Parser and editor data* (`factory` crate)
  - `blueprint.rs`: the stage `agent` allow-list gains `antigravity`,
    `muse`, `opencode` and `kimi`.
  - `edit.rs`: `AGY_EFFORTS` and `MUSE_EFFORTS`, and `effort_levels` arms
    for all four. OpenCode and Kimi get an empty list.
- *Launch rules* (`agent-runtime` crate)
  - `Opener` and `stage_opener` (see the note above for which kinds each
    item covers).
  - `antigravity::PROMPT_FLAG` replaces
    `task_context::ANTIGRAVITY_PROMPT_FLAG`, including in
    `without_task_context`.
  - `unattended_trust_args`, which builds agy's
    `--settings {"trustedWorkspaces":[…]}` with `serde_json`.
  - `context_rides_opener`.
- *Launch* (`harness-app` `workspace/state.rs`)
  - `FirstTurn::apply` takes the kind and uses `stage_opener`.
  - One small helper decides the task-context handling for a (kind, first
    turn) pair: env only, plus the context-path line in the turn.
  - The unattended branch appends `unattended_trust_args` on
    `factory_trust::real_path`.
- *Factory* (`workspace/factory.rs`)
  - `factory_supported` gains Antigravity, and its doc comment changes.
  - `stage_flags`: Antigravity gets `--model` only when a model is set,
    else `--effort`.
  - The start refusal reads "The factory cannot run {agent} yet. Pick
    another agent for this task."
- *Editor* (`workflow_edit.rs`)
  - `AGENT_CHOICES` gains `antigravity`.
  - `agent_label` gains Antigravity, Muse, OpenCode and Kimi.
- *CHANGELOG*: one Added line.

**Done when**

- Unit tests pass for each of these:
  - `factory_supported(Antigravity)` is true, and Grok and `Other` stay
    false. The existing pinning test is updated.
  - `factory_supported(k) == stage_opener(k, "x").is_some()` holds for
    every known kind.
  - `review_agent_options` lists Antigravity when it is installed.
  - Blueprints with `agent: antigravity`, `muse`, `opencode` and `kimi`
    parse, and an unknown agent is still refused.
  - A run snapshot whose `other` stage was rewritten to `antigravity`
    reloads through `load_blueprint_snapshot`.
  - `effort_levels` returns the Behavior 3 lists.
  - `stage_flags(Antigravity, …)` gives `--model m` for (`m`, `high`) and
    for (`m`, none), and `--effort high` for (none, `high`).
- An Antigravity stage's resolved argv has exactly one `-i`, both with and
  without a context file:
  - its text is the launch line, plus the context pointer when there is a
    file;
  - no arg starts with the task-context header.
- An unattended Antigravity stage's argv:
  - starts with `--dangerously-skip-permissions --settings
    {"trustedWorkspaces":[<real path>]}`;
  - has no `--mode accept-edits`;
  - JSON-escapes a path that contains `"` or `\`.
- Guarded launches carry no `--settings`.
- The existing Claude Code, Codex and pi launch tests pass unchanged.
- `cargo test` and `cargo clippy` pass for `factory`, `agent-runtime` and
  `harness-app` (the last built from its own directory).
- Manual checks are reported in the PR:
  - the unattended agy argv under `tmux -L` in a scratch git folder starts
    with no trust prompt and writes `result.json`;
  - a guarded run in a scratch folder shows the trust prompt, then runs the
    `-i` turn after Yes. Remove the trust entry afterwards.
  - if possible, a Ready PR run in an isolated scratch app with its review
    stage on Antigravity.
- The PR description lists the factory's relaunch paths (reload, stall
  recovery, Retry, continue) and which go through `FirstTurn::Stage`.

**Files**

- `crates/factory/src/blueprint.rs`
- `crates/factory/src/edit.rs`
- `crates/agent-runtime/src/lib.rs`
- `crates/agent-runtime/src/task_context.rs`
- `crates/agent-runtime/src/antigravity.rs`
- `crates/harness-app/src/workspace/state.rs`
- `crates/harness-app/src/workspace/factory.rs`
- `crates/harness-app/src/workspace/workflow_edit.rs`
- `CHANGELOG.md`

### 2. Antigravity in the Review overview

**Goal.** Settings → Review can pick Antigravity. The overview then runs
agy headless and read-only, with its models from `agy models`. Chat about
this opens an agy tab on the report, and the workflow chat refuses agy.

**Changes**

- *Review overview* (`review_overview.rs`)
  - `ReviewCli::Antigravity` (serde `antigravity`, last in `ALL`), with its
    label, program and kind.
  - `AGY_REVIEW_ARGS` (`--sandbox`, `--disable-slash-commands` and the
    `--settings` deny list), with the prompt on stdin and no `--print`.
  - `ReviewFollowup::apply` takes the kind and uses `stage_opener`'s args.
  - Look for an agy setting that turns off web search. If none is found,
    the Settings → Review hint says "Antigravity may search the web while
    it reviews."
  - Check the overview's `cwd` against agy's `--continue`. If a headless
    review would become what a later `agy --continue` resumes, run it in a
    snapshot or temp folder instead.
- *Models* (`review_overview/models.rs`): cache
  `review-models-antigravity.json`, `discover` runs `agy models`, and
  `decode` reads `id\tlabel` lines.
- *Workflow chat* (`workflow_chat.rs`): `chat_availability(Antigravity)`
  returns "Antigravity can't limit its edits to the workflow."
- *Editor* (`workflow_edit.rs`): `model_cli(Some("antigravity"))` maps to
  `ReviewCli::Antigravity`, so the editor offers agy's model catalog.
- Every other exhaustive `match` on `ReviewCli` gains its arm, including
  the Settings → Review UI.
- *CHANGELOG*: one Added line.

**Done when**

- Unit tests pass for each of these:
  - `ReviewCli::Antigravity` round-trips through `ReviewPreferences` as
    `antigravity`, and `ALL` has five entries.
  - The Antigravity overview command has the Behavior 10 args, no
    `--print`, and `--model m` when a model is set.
  - `decode` reads real `agy models` output and skips the "Fetching…"
    line.
  - The follow-up sends `-i <turn>` for Antigravity and still `-- <turn>`
    for Claude Code, Codex and pi.
  - `chat_availability` and `model_cli` give the values above.
- Clippy and tests are green, as in item 1.
- Manual check: an overview of a small change in a scratch repo runs on
  Antigravity, gives a report and leaves `git status` clean. The PR says
  whether web search could be turned off.

**Files**

- `crates/harness-app/src/review_overview.rs`
- `crates/harness-app/src/review_overview/models.rs`
- `crates/harness-app/src/workspace/workflow_chat.rs`
- `crates/harness-app/src/workspace/workflow_edit.rs`
- the Settings → Review UI file(s) that match on `ReviewCli`
- `CHANGELOG.md`

### 3. Muse and OpenCode in the factory

**Goal.** Muse and OpenCode can be the Review agent, a task's Run as
factory agent, and a workflow stage's agent.

**Changes**

- `stage_opener`:
  - Muse: `--`, after its `-c hooks=…` overlay and flags.
  - OpenCode: `--prompt`, after the launcher and `--auto`.
- `context_rides_opener` already covers both, so the context goes into the
  turn and is never a second opener.
- `stage_flags`:
  - Muse: `--model` and `--reasoning-effort`;
  - OpenCode: no flags.
- `factory_supported` gains both kinds.
- `AGENT_CHOICES` gains `muse` and `opencode`.
- *CHANGELOG*: one Added line.

**Done when**

- Unit tests pass for each of these:
  - `factory_supported` is true for Muse and OpenCode, and the drift test
    still passes.
  - Both kinds appear in `review_agent_options` when installed, and in the
    editor's Agent picker.
  - A Muse stage's argv ends in `-- <turn>` after its overlay and flags,
    with no positional context.
  - `stage_flags(Muse, …)` gives `--model` and `--reasoning-effort`.
  - An OpenCode stage's argv has `--prompt <turn>` and no positional
    context, and `stage_flags(OpenCode, …)` is empty.
- Clippy and tests are green, as in item 1.
- Manual checks are reported in the PR:
  - an unattended OpenCode stage argv under `tmux -L` in a scratch git
    folder runs the turn and writes `result.json`;
  - the same for Muse once it is signed in. If it can't be signed in, the
    PR says so and the Muse rows stay unverified.

**Files**

- `crates/agent-runtime/src/lib.rs`
- `crates/agent-runtime/src/muse.rs`
- `crates/agent-runtime/src/opencode.rs`
- `crates/harness-app/src/workspace/factory.rs`
- `crates/harness-app/src/workspace/state.rs` (tests)
- `crates/harness-app/src/workspace/workflow_edit.rs`
- `CHANGELOG.md`

### 4. Kimi in the factory

**Goal.** Kimi can run factory stages. Its turn is typed in once Kimi is
up and no longer asks "Trust this folder?". Unattended runs pre-trust the
folder in Kimi's own store and take that trust back later. Kimi tabs in a
task with a context file launch again.

**Changes**

- *Launch rules*
  - `stage_opener(Kimi)` returns `Typed`, and `context_rides_opener(Kimi)`
    is true.
  - `stage_flags(Kimi)` gives `-m` only.
  - `factory_supported` gains Kimi, and `AGENT_CHOICES` gains `kimi`.
- *Typing the turn*
  - `wait_until_agent_ready` moves out of `oo_hub.rs` into a shared place.
  - When a factory stage tab opens with a `Typed` opener, a named thread
    waits for Kimi. It then polls `tmux capture-pane` every second while
    the pane shows "Trust this folder?". After that it types the turn as
    one line with `send-keys -l`, then sends Enter after a pause.
  - A failure is logged, and the run's stall handling takes over.
- *Refusal*: `refusal_with` refuses a `Typed` stage without tmux, with
  "{stage} needs Kimi, which the factory can only start in a tmux session".
- *Pre-trust* (`factory_trust.rs`)
  - A Kimi arm writes the trust file
    `~/.kimi-code/workspace-trust/wd_<name>_<sha256(real path)[:12]>`.
    It writes the file only when it is absent, via a temp file and rename.
  - The file is listed in the ledger (`ledger_agent` gains `"kimi"`), and
    the sweep deletes it.
  - `AgentHomes` gains Kimi's home.
- *`--system-prompt` fix*
  - Drop the Kimi arm's args in `apply_task_context`, so Kimi gets only
    `HARNESS_TASK_CONTEXT`.
  - Remove Kimi from `takes_system_prompt`.
- *CHANGELOG*: an Added line, plus a Fixed line for the Kimi launch.

**Done when**

- Unit tests pass for each of these:
  - `factory_supported(Kimi)` is true, and the drift test still passes.
  - A Kimi stage is refused without tmux, with the Behavior 4 text.
  - A Kimi stage's argv has no `--system-prompt` and no turn.
  - The screen check holds off while captured pane text shows "Trust this
    folder?", and lets the turn through once that text is gone.
  - The pre-trust file name matches Kimi's for a plain folder name and for
    one with a space and a dot, checked against a file Kimi wrote itself.
  - The ledger lists the file. The sweep deletes it once the worktree is
    gone, and keeps a file the owner already had.
  - A Kimi tab in a task with a context file launches (no
    `--system-prompt`).
- Clippy and tests are green, as in item 1.
- Manual check: once Kimi is logged in, an unattended Kimi stage in a
  scratch git folder starts with no trust question, gets the typed turn and
  writes `result.json`. If Kimi can't be logged in, the PR says so.

**Files**

- `crates/agent-runtime/src/lib.rs`
- `crates/agent-runtime/src/task_context.rs`
- `crates/agent-runtime/src/kimi.rs`
- `crates/harness-app/src/workspace/factory.rs`
- `crates/harness-app/src/workspace/factory_trust.rs`
- `crates/harness-app/src/workspace/oo_hub.rs`
- `crates/harness-app/src/workspace/state.rs`
- `crates/harness-app/src/workspace/workflow_edit.rs`
- `CHANGELOG.md`

## Coverage

| # | Requirement (spec) | Items |
|---|---|---|
| B1 | Review agent list: Other agent, Same as the task, then installed factory-drivable kinds (adds Antigravity, Muse, OpenCode, Kimi); Grok not listed; default unchanged | 1, 3, 4 |
| B2 | Run as factory offered for a task of any of the seven kinds | 1, 3, 4 |
| B3a | Workflow files accept `agent: antigravity/muse/opencode/kimi` | 1 |
| B3b | Editor Agent picker offers Antigravity, Muse, OpenCode, Kimi | 1, 3, 4 |
| B3c | Editor Effort picker per agent (agy, Muse levels; none for OpenCode/Kimi) | 1 |
| B3d | Editor Model picker: agy catalog; Default plus file value for Muse/OpenCode/Kimi | 2 |
| B4a | Start refusal "The factory cannot run {agent} yet. Pick another agent for this task." | 1 |
| B4b | Kimi stage refused without tmux | 4 |
| B-turn | Stage turn is the launch line; context rides the turn as a pointer, never a second opener; `HARNESS_TASK_CONTEXT` still set | 1, 3, 4 |
| B5 | Antigravity stage: `-i` opener, `--model` beats `--effort`, `--settings` trust per launch unattended, guarded asks | 1 |
| B6 | Muse stage: overlay, `--model`, `--reasoning-effort`, `-- <turn>` | 3 |
| B7 | OpenCode stage: `--prompt <turn>`, model and effort ignored | 3 |
| B8 | Kimi stage: typed turn after trust question gone, `-m`, unattended pre-trust with ledger and sweep, terminal-only | 4 |
| B9 | Run proceeds on result.json and quiet clocks for every new kind | 1, 3, 4 |
| B10 | Review overview runs agy headless, read-only deny list, prompt on stdin, models from `agy models`; web-search hint if not blockable | 2 |
| B11 | Chat about this opens agy with `-i <report>` and the review's model, no context opener | 2 |
| B12 | Workflow chat refuses Antigravity | 2 |
| E1 | Not-installed agent not listed; workflow naming it refused "isn't installed" | 1, 3, 4 |
| E2 | Custom launch command refused as now | 1 |
| E3 | Older build rejecting new names in a run snapshot is accepted (no work) | 1 |
| E4 | Relaunch paths read and listed in the PR description; restart path unchanged | 1 |
| E5 | Kimi trust file name checked with a space and a dot | 4 |
| D1 | Antigravity in both the factory and the Review overview | 1, 2 |
| D2 | Muse, Kimi and OpenCode in the factory; Grok not added | 3, 4 |
| D3 | An Antigravity task can Run as factory | 1 |
| A1 | Muse, OpenCode and Kimi tasks can Run as factory (one predicate) | 3, 4 |
| A2 | Default "Other agent" stays Codex (Claude Code on Codex) | 1 |
| A3 | Muse, OpenCode and Kimi not added to the Review overview | 2 |
| A4 | OpenCode ignores model and effort without a warning | 3 |
| A5 | agy review may search the web, disclosed in Settings → Review | 2 |
| A6 | Kimi `--system-prompt` dropped; plain Kimi tabs lose context until a follow-up | 4 |
| A7 | Attached images not passed as flags to the new agents | 1, 3, 4 |
| A8 | No persisted agy trust; trust per launch via `--settings` | 1 |
| V1 | PR 1: `factory_supported(Antigravity)` true, test updated, Grok/Other false | 1 |
| V2 | PR 1: drift test `factory_supported == stage_opener.is_some()` | 1, 3, 4 |
| V3 | PR 1: `review_agent_options` lists Antigravity | 1 |
| V4 | PR 1: new agent names parse; unknown refused; rewritten snapshot reloads | 1 |
| V5 | PR 1: `effort_levels` lists | 1 |
| V6 | PR 1: `stage_flags(Antigravity)` cases | 1 |
| V7 | PR 1: `stage_opener` table (grows per item; see the note above) | 1, 3, 4 |
| V8 | PR 1: exactly one `-i`, context pointer, no header arg | 1 |
| V9 | PR 1: unattended agy argv prefix, no `--mode accept-edits`, JSON-escaped path; guarded no `--settings` | 1 |
| V10 | PR 1: Claude Code, Codex, pi launches unchanged | 1 |
| V11 | PR 1: refusal text | 1 |
| V12 | PR 1: manual unattended agy stage under `tmux -L`; scratch-app Ready PR run if possible | 1 |
| V13 | PR 1: guarded manual trust check | 1 |
| V14 | PR 1: relaunch paths in the PR description | 1 |
| V15 | PR 2: serde round-trip, `ALL` has five | 2 |
| V16 | PR 2: overview args test | 2 |
| V17 | PR 2: `decode` agy models test | 2 |
| V18 | PR 2: follow-up `-i` for agy, `--` for others | 2 |
| V19 | PR 2: `chat_availability(Antigravity)` | 2 |
| V20 | PR 2: `model_cli(Some("antigravity"))` | 2 |
| V21 | PR 2: manual overview leaves the tree clean; web-search finding stated | 2 |
| V22 | PR 3: Muse and OpenCode supported, listed, in editor | 3 |
| V23 | PR 3: Muse argv and flags | 3 |
| V24 | PR 3: OpenCode argv and empty flags | 3 |
| V25 | PR 3: manual OpenCode stage | 3 |
| V26 | PR 3: manual Muse stage or stated unverified | 3 |
| V27 | PR 4: Kimi supported; refused without tmux | 4 |
| V28 | PR 4: Kimi argv; screen check unit test | 4 |
| V29 | PR 4: trust file name, ledger, sweep | 4 |
| V30 | PR 4: Kimi tab with context launches | 4 |
| V31 | PR 4: manual Kimi stage or stated unverified | 4 |
| V32 | Every PR: tests and clippy for factory, agent-runtime, harness-app; no fmt on harness-app | 1, 2, 3, 4 |
| V33 | Every PR: CHANGELOG Unreleased line | 1, 2, 3, 4 |
| V34 | Every PR: app text has no em-dashes or Oxford commas | 1, 2, 3, 4 |
