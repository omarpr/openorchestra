# More review agents: Antigravity, Muse, OpenCode and Kimi (OO-7)

## Problem

Linear OO-7 asks to "support more agents as other agents for review,
specially antigravity using agy". Two surfaces review work today, and both
offer only a few agents:

- **The factory's review stage.** An `agent: other` stage (the Ready PR
  workflow's `self_review`), picked in New Task's **Review agent** list.
  It runs only on Claude Code, Codex or pi, because `factory_supported`
  covers only those three: the factory hands a stage its prompt as
  `-- <prompt>`, and the other CLIs open a session differently.
- **The Review overview's one-shot reviewer** (`ReviewCli`: Codex, Claude
  Code, pi, Grok), picked in Settings → Review.

The requester decided:
- Antigravity (`agy`) is added to **both** surfaces.
- "More agents" also means **Muse, Kimi and OpenCode** as factory agents.
  (Grok stays out: see Decisions.)
- An Antigravity task can itself **Run as factory**, not only review.

Each of these agents already exists in the app as a full agent kind
(runtime, status hook or terminal-only, unattended args, install entry,
icon). What is missing is the factory's ability to drive each one: hand it
a stage turn, the stage's model and effort, and a folder it trusts without
asking. For Antigravity the Review overview also needs a read-only headless
launch.

This is four pieces of work. They are planned as four pull requests (see
Delivery).

## Behavior

### New Task and workflows

1. **Review agent list.** New Task → Run as factory → Review agent reads:
   Other agent, Same as the task, then each installed agent the factory can
   drive, in the existing order of `installed`. After this change that is
   Claude Code, Codex, pi, Antigravity, Muse, OpenCode and Kimi (when
   installed). Grok is still not listed. Picking one makes every
   `agent: other` stage of the run use it. The default "Other agent" is
   unchanged: Codex, or Claude Code on a Codex task.
2. **Run as factory** is offered when the task's own agent is any of those
   seven. Every stage then runs on that agent.
3. **Workflow files** accept `agent: antigravity`, `agent: muse`,
   `agent: opencode` and `agent: kimi` on an agent stage. The workflow
   editor's Agent picker offers Antigravity, Muse, OpenCode and Kimi. Its
   Effort picker offers, per agent:
   - Antigravity: `low`, `medium`, `high`, `xhigh`, `max`.
   - Muse: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`,
     `ultra`.
   - OpenCode and Kimi: no effort levels (they have no effort flag).
   The Model picker offers Antigravity's model catalog (from `agy models`,
   the same catalog Settings → Review uses). For Muse, OpenCode and Kimi it
   offers Default plus any value already in the file.
4. **Refusals.** The start refusal for a task agent the factory cannot run
   reads: "The factory cannot run {agent} yet. Pick another agent for this
   task." The per-stage refusals stay as they are (not installed, custom
   launch command, no unattended mode). One is added for Kimi: "{stage}
   needs Kimi, which the factory can only start in a tmux session" when the
   app runs without tmux (see Kimi below).

### How each agent's stage starts

Every stage tab starts on the stage's instructions at once, without the
user typing anything. The **stage turn** is the factory launch line ("Read
and follow the openOrchestra factory instructions in `<prompt.md>`."). For
an agent that takes the task context as its opening message instead of a
system prompt (Antigravity, Muse, OpenCode and Kimi), the task context is
**not** sent as a second opener. When the task has a context file, the
turn gains "The task's context is in `<path>`." after a blank line (a space
instead of the blank line for Kimi, whose turn is typed as one line).
`HARNESS_TASK_CONTEXT` is still set in the env for every agent.

| Agent | Opener | Model | Effort | Folder trust, unattended | Folder trust, guarded |
|---|---|---|---|---|---|
| Antigravity | `-i <turn>` | `--model m` | `--effort e`, only when no model is set | `--settings '{"trustedWorkspaces":["<real path>"]}'` per launch | agy asks; the user answers |
| Muse | `-- <turn>` | `--model m` | `--reasoning-effort e` | `--trust-workspace` (already in its unattended args) | Muse asks; the user answers |
| OpenCode | `--prompt <turn>` | not passed | not passed | none needed | none needed |
| Kimi | typed in once Kimi is up | `-m m` | not passed | `KIMI_CODE_TRUST_WORKSPACE=1` per launch, and pre-trusted in Kimi's own trust store, taken back later | Kimi asks; the user answers, then the turn is typed |

Details per agent:

5. **Antigravity.**
   - Guarded: `agy --mode accept-edits [--model m | --effort e] -i "<turn>"`.
   - Unattended: `agy --dangerously-skip-permissions --settings
     '{"trustedWorkspaces":["<worktree real path>"]}' [--model m | --effort
     e] -i "<turn>"`. No trust prompt, no permission prompts, and nothing is
     written to the owner's `~/.gemini/antigravity-cli/settings.json`.
   - agy's model ids already carry an effort tier (`gemini-4-neon-high`),
     and agy drops **both** flags and uses its default model when `--model`
     and `--effort` disagree. So a stage with a `model` gets `--model`
     only, and a stage with only an `effort` gets `--effort` (the Ready PR
     `self_review` sets `effort: high`, so that is the common case).
   - Unknown values do not stop the launch: agy warns in its tab and uses
     its default model.
6. **Muse.** `muse [unattended args] [--model m] [--reasoning-effort e] --
   "<turn>"`. Its hooks overlay (`-c hooks=…`) stays in front, as now.
   Under guarded, Muse shows "Do you trust this workspace?" in a new
   worktree, and the user answers it.
7. **OpenCode.** `opencode [--auto] --prompt "<turn>"`, through the
   existing `opencode-remote-launch.mjs` launcher. The turn is submitted at
   once and the TUI stays open. A stage's `model` and `effort` are ignored
   on OpenCode: its TUI has no flag for either (`--model` is refused, and a
   `model` key in its inline config was not honored). OpenCode showed no
   folder-trust prompt.
8. **Kimi.** Kimi's TUI takes no opening prompt (`-p` is non-interactive
   only), so the stage turn is **typed in**:
   - The tab launches `kimi [--auto] [-m m]`. Once Kimi is in the
     foreground and has settled, the app types the turn as one line and
     presses Enter, as it already does for `oo` helpers.
   - Before typing, the app reads the pane. While it shows Kimi's "Trust
     this folder?" question (2.9.0: "Trust this project?" with "Trust and
     continue"), it does not type, and it types only once the screen is
     drawn and has held still for a read. It checks again every second
     until the question is gone or the tab closes. Under guarded the user
     answers it. Under unattended the folder was pre-trusted (below), so
     the question shows only if that failed, and the run then visibly waits
     on the user instead of typing into a menu.
   - Unattended, the launch sets `KIMI_CODE_TRUST_WORKSPACE=1`, which
     trusts the project for that launch and writes nothing (Kimi 2.9.0;
     needed there, since 2.9.0 keys a linked worktree by its main checkout).
   - Unattended pre-trust: before launch the app also writes
     `~/.kimi-code/workspace-trust/wd_<folder name>_<first 12 hex of
     sha256(real path)>` containing `{"root":"<real path>","trustedAt":<ms>}`,
     unless that file already exists. It lists the file in the pre-trust
     ledger, and the sweep deletes it once the worktree is gone, as for
     Claude Code and Codex.
   - Kimi has no status hook (terminal-only), so the factory sees the
     stage only through `result.json`, its quiet clocks and the screen
     rules. While its tab is open the tick takes it as at work in an
     unknown state: it is never parked as "not started", and it parks once
     its screen has sat still past the quiet clocks.
   - Without tmux nothing can be typed in, so a Kimi stage is refused at
     start (Behavior 4).
9. **The run proceeds as with any agent.** The stage ends when it writes
   `result.json`. Idle, stall and nudge handling use each agent's status
   signal (best-effort hooks for Antigravity and Muse, OpenCode's TUI
   plugin, none for Kimi). If a hook could not be installed, the stage
   still runs on the result file and the quiet clocks. agy's hooks have no
   "waiting on you" event, so a guarded agy stage at a permission prompt
   looks quiet, not Waiting.

### Review overview (Settings → Review)

10. **Antigravity is a Review overview CLI.** Settings → Review lists
    Antigravity after Grok. Its model list comes from `agy models`. The
    overview runs:
    `agy --sandbox --disable-slash-commands --settings
    '{"permissions":{"deny":["command(*)","write_file(*)","mcp(*)","execute_url(*)","unsandboxed(*)"]}}'
    [--model m]`, with the review prompt on **stdin** and no `--print`
    flag. agy runs headless when stdin is not a terminal. `--print` takes
    the prompt as its own value and can't read stdin, and a review prompt
    is too long for argv.
    - It can read files. It cannot write files, run shell commands, use
      MCP tools or fetch URLs.
    - It **can still search the web.** No permission rule or flag found so
      far blocks agy's web search (`search_web(*)` did not match). The
      implementer looks for a setting that does (see Approach). If none
      exists, the Settings → Review hint for Antigravity says "Antigravity
      may search the web while it reviews."
    - **As built (PR 2):** no setting exists, but a project agent's
      `tools` list is its whole tool set. The overview runs as
      `--agent openorchestra-review` (only `read_file`), from a temp folder
      that holds the agent file and is trusted for that launch only. This
      removes `search_web` (probed on agy 1.5.25), so there is no hint. The
      temp folder also keeps the saved headless conversation out of a later
      `agy --continue` in the task folder, which resumes the last
      conversation in its own folder. No `--add-dir`: an added repo's
      `.agents/agents` can replace the agent by name.
11. **"Chat about this"** on an Antigravity overview opens an Antigravity
    tab whose first turn is the report, sent as `-i "<turn>"` with the
    review's model. The task context opener is not sent beside it.
12. **The workflow chat** (Workflows page) refuses Antigravity like pi and
    Grok: "Antigravity can't limit its edits to the workflow."

### Edge cases

- An agent that isn't installed is not listed in Review agent. A workflow
  that names it is refused with "… needs {agent}, which isn't installed".
- An agent with a custom launch command (Settings → Agents) is refused as
  now ("… with a custom launch command").
- A run whose stage agent is one of the new kinds, reloaded by an **older
  build** that shares `~/.openorchestra`, fails: the older parser rejects
  `agent: antigravity` (and the others) in the run's blueprint snapshot.
  This is accepted. Dev and release builds already share state.
- **Relaunches.** A stage tab relaunched without a stage turn (the restart
  path's continue, see `continue_next_agent` in `agent_restart.rs`)
  carries neither the unattended args, Antigravity's `--settings` trust nor
  a retyped Kimi turn. agy then shows its trust prompt again, and the run
  waits on the user. That is the cost of writing no trust to disk for agy.
  The implementer reads the factory's own relaunch paths (reload, stall
  recovery, Retry), confirms which go through a `FirstTurn::Stage` (and so
  get the args, the trust and, for Kimi, a typed turn) and lists them in the
  PR description. Changing the restart path is not in scope.
- A worktree folder whose name holds characters Kimi rewrites in its trust
  file name: a space becomes `-` and a dot stays (verified). For any other
  character the implementer checks Kimi's rule (one folder with `@`, `+`
  and a non-ASCII letter). If the pre-trust file name does not match
  Kimi's, Kimi asks and the run waits on the user (Behavior 8).
- **Older builds and the review preferences.** `prefs.json`
  (`review_overview`, `workflow_chat`) and `review-tabs.json` (each stored
  overview's preferences) hold `ReviewCli` values as the CLI and as
  `models` keys. Both loaders fall back to defaults when parsing fails, so an
  older build that met `"antigravity"` there would reset **all** prefs (and
  drop every stored review tab), then save over the newer build's files.
  So a `ReviewCli` an older build does not know is never written where it
  reads one (PR 2, Approach). An older build then shows Codex as the review
  CLI, and its next save drops the Antigravity choice. That is accepted.

## Approach

### Shared (PR 1)

**`crates/factory/src/blueprint.rs`** (~line 535): add `"antigravity"`,
`"muse"`, `"opencode"` and `"kimi"` to the stage `agent` allow-list. This
is required, not optional: `with_review_agent` writes the picked kind's name
into the run's blueprint snapshot, and `load_blueprint_snapshot` re-parses
it on every load. Update any test that lists the allowed names.

**`crates/factory/src/edit.rs`**: add `AGY_EFFORTS` and `MUSE_EFFORTS`
(values in Behavior 3) and arms in `effort_levels` for `antigravity`,
`muse`, `opencode` and `kimi` (the last two return an empty list). The
union for `other`/`None` is unchanged.

**`crates/agent-runtime`** (launch rules live with each agent):
- `lib.rs`: `pub enum Opener { Args(Vec<String>), Typed }` and
  `pub fn stage_opener(kind, prompt) -> Option<Opener>`. When all four PRs
  are in: `Args(["--", p])` for Claude Code, Codex, pi and Muse;
  `Args(["-i", p])` for Antigravity; `Args(["--prompt", p])` for OpenCode;
  `Typed` for Kimi; `None` for Grok and `Other`. Each arm lands in the PR
  that makes its kind supported, so after PR 1 Muse, OpenCode and Kimi
  still return `None`. Each module keeps its flag as a const
  (`antigravity::PROMPT_FLAG = "-i"` replaces
  `task_context::ANTIGRAVITY_PROMPT_FLAG`; `opencode::PROMPT_FLAG =
  "--prompt"`).
- `lib.rs`: `pub fn unattended_trust_args(kind, worktree_real_path) ->
  Vec<String>`: `["--settings", "{\"trustedWorkspaces\":[<json string>]}"]`
  for Antigravity, built with `serde_json` so the path is escaped; empty
  for every other kind.
- `task_context.rs`: `pub fn context_rides_opener(kind) -> bool`, true for
  the kinds whose `apply_task_context` arm pushes the context as an opening
  prompt (Antigravity, Muse, OpenCode, `Other`), and for Kimi (see PR 4).

**`crates/harness-app/src/workspace/state.rs`**:
- `FirstTurn::apply` takes the kind. `Stage` uses `stage_opener`: `Args`
  are appended after the flags; `Typed` appends only the flags and leaves
  the turn for the typing step (PR 4). `Brief` and `Helper` keep `--`
  exactly as now (only for `takes_first_prompt` kinds, not widened here).
- In `AgentLaunchPrep::resolve`: when there is a first turn (Stage or
  Review) and `context_rides_opener(kind)`, set `HARNESS_TASK_CONTEXT` in
  the env but do not call the context's arg-adding part of
  `apply_task_context`. For a Stage, add the "The task's context is in
  `<path>`." line to the turn when `context_path` is `Some`. Put this in one
  small helper returning the context handling for (kind, first turn), so
  "one opener" is unit-testable without launching.
- Unattended branch: after `unattended_launch_args`, append
  `unattended_trust_args(&self.kind, &real_path(&self.path))`, reusing
  `factory_trust::real_path`.
- Argument order for an unattended Antigravity stage:
  `[--dangerously-skip-permissions, --settings, <json>, --model m | --effort
  e, -i, <turn>]`. agy uses Go flag parsing, so every flag precedes the
  prompt.

**`crates/harness-app/src/workspace/factory.rs`**:
- `factory_supported`: add `Antigravity` (PR 1), `Muse` and `OpenCode`
  (PR 3), `Kimi` (PR 4). Its doc comment becomes "the factory can give it a
  stage turn" (`stage_opener` is `Some`). Add a test that
  `factory_supported(k) == stage_opener(k, "x").is_some()` for every known
  kind, so the two never drift.
- `stage_flags`: Antigravity as in Behavior 5; Muse `--model`,
  `--reasoning-effort`; Kimi `-m` only; OpenCode none.
- The start refusal string (~line 5631) as in Behavior 4.
- `review_agent_options`, `factory_offered` and `stage_agent` need no change
  beyond the predicate.

**`crates/harness-app/src/workspace/workflow_edit.rs`**: `AGENT_CHOICES`
gains each kind in the PR that makes it supported, and `agent_label` gains
"Antigravity", "Muse", "OpenCode" and "Kimi". `model_cli` maps
`antigravity` to `ReviewCli::Antigravity` once PR 2 lands.

### Review overview (PR 2)

**`crates/harness-app/src/review_overview.rs`**:
- `ReviewCli::Antigravity` (serde `antigravity`), in `ALL` after Grok;
  `label` "Antigravity", `program` "agy", `agent_kind`
  `Some(AgentKind::Antigravity)`.
- `AGY_REVIEW_ARGS` const with the args of Behavior 10, the deny list built
  once. `command()` arm uses them. The prompt goes on stdin as for the
  others (not through `attach_prompt`). `--model` is appended by the
  existing shared code.
- `ReviewFollowup::apply` takes the kind and sends the report through
  `stage_opener`'s args (`-i` for agy), not a fixed `--`.
- Look for an agy setting that turns off web search: the settings schema
  (`agy` docs, `~/.gemini/antigravity-cli/`), `SearchWebToolConfig`-like
  keys. Add it to `--settings` if found and verified in a probe; otherwise
  add the Settings → Review hint (Behavior 10).
- Check where the overview runs agy (`cwd`). If it is the user's worktree,
  confirm that the saved headless conversation does not become what a
  later `agy --continue` in that folder resumes. If it does, run it in the
  review's snapshot or a temp folder instead.

**`crates/harness-app/src/review_overview/models.rs`**: cache file
`review-models-antigravity.json`; `discover` runs `agy models`; `decode`
reads each stdout line of the form `<id>\t<label>`, skips lines without a
tab (agy prints "Fetching available models..." first) and marks no default.

**`crates/harness-app/src/workspace/workflow_chat.rs`**:
`chat_availability(Antigravity)` returns the refusal of Behavior 12.

The Settings → Review UI and every other exhaustive `match` on `ReviewCli`
gain the arm (the compiler lists them).

**Compatibility with older builds** (Edge cases). `ReviewPreferences` and
`ChatPreferences` get a custom serde shape, in one shared helper:
- `cli`: written as `codex` when the choice is a CLI older builds don't know
  (Antigravity), with the real choice in a new `cli_next` string field.
  Read: `cli_next` when it names a known CLI, else `cli`.
- `models`: only keys older builds know. Models of new CLIs go in a new
  `models_next` map (`"antigravity" → "<id>"`). Read: both merged.
- New fields use `#[serde(default)]`; neither struct denies unknown
  fields, so older builds ignore them.
Every later `ReviewCli` addition goes through the same fields.

### Muse and OpenCode (PR 3)

Mostly table rows: `stage_opener`, `stage_flags`, `factory_supported`,
`AGENT_CHOICES`. No trust work: Muse's `--trust-workspace` is already in its
unattended args, and OpenCode asked for no trust. Confirm the order on the
final argv: Muse's overlay first, the `--` turn last; OpenCode's launcher and
binary first, `--prompt <turn>` after `--auto`.

### Kimi (PR 4)

- **Typing the turn.** Move `wait_until_agent_ready` out of `oo_hub.rs`
  into a shared place. When a factory stage tab opens with a `Typed` opener,
  start a named thread (not the background pool; the wait sleeps) that waits
  until Kimi is up, then polls the pane (`tmux capture-pane`) every second
  while it shows "Trust this folder?", then calls `tmux::send_keys` with the
  one-line turn. `oo_agent_opened` returns early for factory tabs, so this
  needs its own hook where the factory opens a stage tab. Log a failure; the
  stage then looks quiet and the run's own stall handling takes over.
- **Refusal without tmux.** `refusal_with` gains a check: a stage whose
  opener is `Typed` needs tmux (`has_tmux`).
- **Pre-trust.** `factory_trust.rs` gains a Kimi arm: the trust file of
  Behavior 8 under `~/.kimi-code/workspace-trust/` (honor a Kimi home env
  var if Kimi documents one). Write it only when absent, with a temp file
  and rename, and list it in the ledger (`ledger_agent` gains `"kimi"`). The
  sweep deletes a file the app wrote. `AgentHomes` gains Kimi's home.
- **`--system-prompt` fix.** Kimi 2.7.2 rejects `--system-prompt` ("error:
  unknown option"), which `apply_task_context` passes, so any Kimi tab in a
  task with a context file fails to launch today. Remove the Kimi arm's
  args (Kimi gets only `HARNESS_TASK_CONTEXT`), and remove `Kimi` from
  `takes_system_prompt`. A Kimi stage carries the context path in its turn.
  Giving plain Kimi tabs their context another way is a follow-up.

### CHANGELOG.md

One line under Unreleased → Added per PR, for example "Antigravity can run
a factory and review its work: pick it as the Review agent in New Task."
and "Antigravity can write Review overviews (Settings → Review)."

## Delivery

Four pull requests, in this order, each green on its own:

1. **Shared stage launch and Antigravity in the factory.** Parser names,
   `stage_opener`, one-opener rule, `unattended_trust_args`, Antigravity
   flags, refusal text, editor entry.
2. **Antigravity in the Review overview.** `ReviewCli::Antigravity`,
   models, follow-up chat, editor model catalog.
3. **Muse and OpenCode in the factory.**
4. **Kimi in the factory.** Typed turn, trust wait, Kimi pre-trust, the
   `--system-prompt` fix.

## Decisions

Decided by the requester:
- Antigravity is added to the factory **and** the Review overview
  (`ReviewCli::Antigravity`, `agy` headless, read-only args, its models
  list).
- "More agents" also covers Muse, Kimi and OpenCode in the factory.
- An Antigravity task can Run as factory, not only review.

Assumptions:
- Grok is not added to the factory. The requester picked the answer that
  named Muse, Kimi and OpenCode, not the one that named Grok. *Assumption.*
- Muse, OpenCode and Kimi tasks can also Run as factory, as Antigravity can:
  one predicate gates both uses. *Assumption.*
- The default "Other agent" stays Codex (Claude Code on a Codex task).
  *Assumption.*
- Muse, OpenCode and Kimi join the factory only, not the Review overview.
  *Assumption* (the requester's answer named Antigravity for the overview).
- OpenCode stages ignore `model` and `effort`, with no warning.
  *Assumption.*
- Antigravity's review may search the web if no setting turns it off,
  disclosed in Settings → Review. *Assumption* (see open questions).
- The Kimi `--system-prompt` launch failure is fixed in PR 4 by dropping
  the flag; plain Kimi tabs lose their task context until a follow-up.
  *Assumption.*
- Images attached to a task are not passed as flags to the new agents
  (Muse has `--image`); stages find them by path in the brief. *Assumption.*
- No persisted trust for agy: a relaunch without a stage turn meets the
  trust prompt again. *Assumption.*

Decided from evidence (probes on this Mac in throwaway git folders, on a
private tmux socket):
- **agy 1.5.25.** `agy -- "p"` is refused ("Prompts are read only from
  -p/--print, -i/--prompt-interactive, or stdin"); `-i` opens and stays
  open. A new folder asks for trust, also with
  `--dangerously-skip-permissions`; `--settings
  '{"trustedWorkspaces":[…]}'` skips it and leaves `settings.json`
  unchanged. `--model` alone and `--effort` alone work; a conflicting pair
  falls back to the default model; `--effort minimal` only warns.
- **agy headless.** Piped stdin without `--print` runs one turn and exits
  0, `--model` included. `--print ""` fails ("empty prompt"), and `--print`
  before other flags takes the next flag as the prompt. With no rules,
  headless agy **wrote a file and ran `touch`**. With the deny list of
  Behavior 10 it read `a.txt` but both writes and `ls` were denied, even
  though the owner's settings allow `command(ls)`. Web search still worked
  with `search_web(*)` and `read_url_content(*)` denied. `--mode plan`
  blocks writes but turns the answer into an implementation plan, so it is
  not used.
- **Muse 1.4.25.** With its unattended args (`--trust-workspace`) it went
  past the trust question to a sign-in screen. Without them it asked "Do
  you trust this workspace?". Muse is not signed in on this Mac, so the
  `-- <turn>` opener and `--reasoning-effort` were not seen running.
- **OpenCode 2.4.3.** `opencode --auto --prompt "Reply … PINEAPPLE."`
  submitted the turn, answered and stayed open, with no trust question.
  `opencode --model …` fails ("Unrecognized flag: --model").
  `OPENCODE_CLI_CONFIG_CONTENT='{"model":…}'` did not change the model.
- **Kimi 2.7.2.** Asks "Trust this folder?" also with `--auto`. Trusting
  wrote `~/.kimi-code/workspace-trust/wd_kimi-u_a775a38fc59e` containing
  `{"root":"<real path>","trustedAt":<ms>}`, and `a775a38fc59e` is the
  first 12 hex of sha256 of the real path. A trust file written **by
  hand** in that form for a fresh folder (no `projects.json` entry yet)
  made `kimi --auto` skip the question. For a folder named `my repo.v2`
  Kimi wrote `wd_my-repo.v2_<hash>`: the space became `-`, the dot stayed.
  A turn typed with `send-keys -l`
  then Enter after a pause was submitted (Enter sent at once added a new
  line instead). Kimi is not logged in on this Mac ("LLM not set"), so a
  full turn was not seen. `--system-prompt` is an unknown option.
- **Kimi 2.9.0** (auto-updated before PR 4; probed with `KIMI_CODE_HOME`
  pointed at scratch folders, so the owner's store was not touched).
  - The question is now titled "Trust this project?", with a "Trust and
    continue" / "Exit" menu. The screen check holds off on either title and
    on "Trust and continue".
  - Trust is keyed by the project root, which for a **linked worktree is
    its main checkout**. A trust file for the worktree's own path does not
    stop the question there (it does in a plain folder). So for a factory
    worktree the pre-trust file trusts nothing on 2.9.0.
  - `KIMI_CODE_TRUST_WORKSPACE=1` in the env trusts the project for that
    launch and writes nothing. Unattended Kimi stages set it (PR 4), the
    same per-launch posture as agy's `--settings`. The pre-trust file, its
    ledger entry and the sweep stay for a Kimi that keys the folder itself.
  - The file name is Kimi's `encodeWorkDirKey`: the folder name in lower
    case, each run of characters other than `a-z0-9._-` made one `-`,
    dashes trimmed, at most 40 characters (`workspace` if nothing is left);
    then the first 12 hex of sha256 of the path. Kimi wrote
    `wd_n-repo.v2-x_b95b0d970bcd` for a folder named `Ünï @+Repo.V2 x`.
  - A line typed with `send-keys -l`, then Enter after a pause, was
    submitted. `--system-prompt` is still unknown. Kimi is still not logged
    in on this Mac, so a full stage turn was not seen.
- Probe side effects: Kimi's project and trust entries for the scratch
  folders were removed, but the Kimi probes looked like its first run on
  this Mac (`config.toml`, `device_id`, `tui.toml` and `sessions/` were
  written then) and its `projects.json` was rewritten. A Muse device
  sign-in was started and abandoned. agy and OpenCode kept their
  conversations for the scratch folders.

## Validation

PR 1:
- [ ] `factory_supported(&AgentKind::Antigravity)` is true; the test at
      `factory.rs` (~10888) is updated; Grok and `Other` stay false.
- [ ] A test pins `factory_supported(k) == stage_opener(k, _).is_some()`
      for every known kind.
- [ ] `review_agent_options` lists Antigravity when installed
      (`review_agent_options_lead_with_other_and_same`).
- [ ] Blueprints with `agent: antigravity`, `muse`, `opencode` and `kimi`
      parse; an unknown agent is still refused; a run snapshot whose `other`
      stage was rewritten to `antigravity` loads again via
      `load_blueprint_snapshot` (test).
- [ ] `effort_levels` returns the lists of Behavior 3 (edit.rs tests).
- [ ] `stage_flags(Antigravity, …)` returns `["--model", "m"]` for
      (`Some("m")`, `Some("high")`) and (`Some("m")`, `None`), and
      `["--effort", "high"]` for (`None`, `Some("high")`).
- [ ] `stage_opener` returns `--` for Claude Code, Codex and pi, `-i` for
      Antigravity, and `None` for every other kind (PRs 3 and 4 extend this
      test with their kinds).
- [ ] An Antigravity stage's resolved argv has exactly one `-i`, with and
      without a context file; its text is the launch line plus the context
      pointer when there is a file; no arg starts with the task-context
      header (unit test on the helper).
- [ ] An unattended Antigravity stage's argv starts with
      `--dangerously-skip-permissions --settings {"trustedWorkspaces":[…]}`
      on the real path, has no `--mode accept-edits`, and JSON-escapes a
      path containing `"` or `\` (test). Guarded launches carry no
      `--settings`.
- [ ] Claude Code, Codex and pi stage launches are byte-for-byte unchanged
      (existing tests pass).
- [ ] The start refusal reads "Pick another agent for this task."
- [ ] Manual: the exact argv of an unattended Antigravity stage, run under
      `tmux -L <name>` in a fresh scratch git folder, starts with no trust
      prompt, reads the prompt file and writes a `result.json`. If
      possible, the Ready PR workflow also runs end to end in an isolated
      scratch app (scratch HOME hides logins: link `~/.gemini` in) with
      its review stage on Antigravity, and the run reaches the next stage.
- [ ] Guarded manual check, in a scratch folder whose trust entry is
      removed afterwards: the trust prompt shows; after Yes, agy runs the
      `-i` turn without retyping.
- [ ] The relaunch paths are listed in the PR description (Edge cases).

PR 2:
- [ ] `ReviewCli::Antigravity` round-trips through `ReviewPreferences`
      serde as `antigravity`; `ALL` has five entries.
- [ ] The overview command for Antigravity has the args of Behavior 10,
      no `--print`, and `--model m` when set (unit test on the args).
- [ ] `decode(Antigravity, …)` reads `id\tlabel` lines and skips the
      "Fetching…" line (test with the real `agy models` output shape).
- [ ] `ReviewFollowup::apply` for Antigravity sends `-i <turn>`; Claude
      Code, Codex and pi still send `-- <turn>`.
- [ ] `chat_availability(Antigravity)` is the refusal of Behavior 12.
- [ ] Older-build test, like `panes_state`'s "older build can read
      panes.json": `Prefs` and a `review-tabs.json` sidecar saved with
      Antigravity chosen and an Antigravity model parse with a copy of
      the four-variant `ReviewCli` (and its `ReviewPreferences`); the
      current build reads them back as Antigravity with its model.
- [ ] `model_cli(Some("antigravity"))` is `Some(ReviewCli::Antigravity)`.
- [ ] Manual: an overview of a small change in a scratch repo runs on
      Antigravity, produces a report, and leaves the scratch tree unchanged
      (no new files, `git status` clean). The PR says whether web search
      could be turned off.

PR 3:
- [ ] `factory_supported` is true for Muse and OpenCode; both are in the
      Review agent list and the editor.
- [ ] A Muse stage's argv ends in `-- <turn>` after its overlay and
      flags, with no positional context; `stage_flags(Muse, …)` gives
      `--model`, `--reasoning-effort`.
- [ ] An OpenCode stage's argv has `--prompt <turn>` and no positional
      context; `stage_flags(OpenCode, …)` is empty.
- [ ] Manual (OpenCode): an unattended stage argv under `tmux -L` in a
      scratch git folder runs the turn and writes `result.json`.
- [ ] Manual (Muse): the same, once Muse is signed in. If it can't be
      signed in, the PR says so and the Muse rows stay unverified.

PR 4:
- [ ] `factory_supported(Kimi)` is true; a Kimi stage is refused without
      tmux with the text of Behavior 4.
- [ ] A Kimi stage's argv has no `--system-prompt` and no turn; the turn
      is typed only after the pane no longer shows "Trust this folder?"
      (unit test on the screen check with captured pane text).
- [ ] The Kimi pre-trust file name matches Kimi's for a plain folder
      name, for `my repo.v2` (`wd_my-repo.v2_<hash>`) and for the other
      characters checked (unit test); the ledger lists it; the sweep deletes
      it after the worktree is gone and keeps a file the owner had already.
- [ ] Manual, no login needed (the trust question shows before login):
      with the app's pre-trust file in place, `kimi --auto` in a fresh
      scratch git folder under `tmux -L` opens with no trust question.
      Remove the file and Kimi's `projects.json` entry afterwards.
- [ ] A Kimi tab in a task with a context file launches again (no
      `--system-prompt`).
- [ ] Manual, needs a Kimi login: an unattended Kimi stage in a scratch
      git folder starts with no trust question, receives the typed turn and
      writes `result.json`. If Kimi can't be logged in, the PR says so.

Every PR:
- [ ] `cargo test` and `cargo clippy` pass for `factory`, `agent-runtime`
      and `harness-app`. `harness-app` is built from its own directory.
      `cargo fmt` is not run on `harness-app`.
- [ ] CHANGELOG.md has its Unreleased line.
- [ ] App text has no em-dashes or Oxford commas.
