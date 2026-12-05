# Antigravity as a factory review agent (OO-7)

## Problem

Linear OO-7 asks to "support more agents as other agents for review,
specially antigravity using agy". Today a factory run's review stage (an
`agent: other` stage, picked in New Task's **Review agent** list) can only
run on Claude Code, Codex or pi. The list hides every other installed agent
because `factory_supported` covers only those three.

Antigravity (`agy`) is already a full agent kind in the app: it has a
runtime, a status hook shim, unattended args, an install entry and an icon.
What is missing is the factory's ability to drive it. That means handing
it a stage prompt, the stage's model and effort, and a folder it trusts
without asking. The requester wants Antigravity first. "More agents" is
read as making the mechanism per-agent, so others can follow (see Open
questions).

## Behavior

1. **New Task → Run as factory → Review agent.** When `agy` is installed,
   the list reads: Other agent, Same as the task, then each installed agent
   the factory can drive, now including **Antigravity**, in the existing
   order of `installed`. Picking it makes every `agent: other` stage of the
   run (the Ready PR workflow's `self_review`) run on Antigravity.
2. **The review stage opens an Antigravity tab** titled like any stage tab.
   It starts on the stage's instructions at once, without the user typing
   anything:
   - Guarded workflow: `agy --mode accept-edits -i "<stage turn>"`, plus
     `--model`/`--effort` when the stage sets them. Antigravity shows its
     own folder-trust prompt in a new worktree, as Claude Code does under
     guarded. The user answers it.
   - Unattended workflow: `agy --dangerously-skip-permissions --settings
     '{"trustedWorkspaces":["<worktree real path>"]}' -i "<stage turn>"`,
     plus model and effort flags. No trust prompt and no permission prompts.
     Nothing is written to the owner's `~/.gemini/antigravity-cli/settings.json`.
3. **The stage turn** is one `-i` argument. Its text is the factory launch
   line ("Read and follow the openOrchestra factory instructions in
   `<prompt.md>`."). When the task has a context file, a blank line and
   "The task's context is in `<path>`." follow. No second `-i` is sent: the
   task-context opener that a plain Antigravity tab gets is not added to a
   stage launch. `HARNESS_TASK_CONTEXT` is still set in the env.
4. **Model and effort.** agy's model ids already carry an effort tier
   (`gemini-4-neon-high`, `claude-opus-5-5-low`: see `agy models`), and
   agy drops **both** flags and uses its default model when `--model` and
   `--effort` disagree. So:
   - A stage with a `model` gets `--model <value>` only. Its `effort`, if
     any, is not passed: the model id decides the tier.
   - A stage with only an `effort` gets `--effort <value>`. The Ready PR
     workflow's `self_review` sets `effort: high`, so this is the
     common case.
   - Values pass as written. An unknown effort (for example Codex's
     `minimal`) or model does not stop the launch: agy prints a warning
     in its tab and uses its default model.
5. **The run proceeds as with any agent.** The stage ends when it writes
   `result.json`. Idle, stall and nudge handling use Antigravity's
   best-effort status hook. If the hook could not be installed (the repo
   tracks `.agents/hooks.json`, or `.agents` is a symlink), the stage still
   runs. The factory then relies on the result file and its quiet clocks,
   with no pill. agy's hooks have no "waiting on you" event, so a guarded
   stage sitting at a permission prompt looks quiet, not Waiting, and is
   handled by the same quiet-clock and screen rules as any quiet agent.
6. **An Antigravity task can itself run as factory.** "Run as factory" is
   offered when the task's agent is Antigravity, and every stage then runs
   on agy. The default "Other agent" for such a task stays Codex. This
   follows from widening one predicate (see Decisions).
7. **Workflow files and the workflow editor** accept `agent: antigravity` on
   an agent stage. The editor's Agent picker offers **Antigravity**. Its
   Effort picker offers `low`, `medium`, `high`, `xhigh` and `max`. Its Model
   picker offers Default plus any value already in the file (no Antigravity
   model catalog in this change).
8. **Refusals.** The start refusal for a task agent the factory cannot run
   reads: "The factory cannot run {agent} yet. Use Claude Code, Codex, pi or
   Antigravity." The per-stage refusals stay as they are. They cover an
   agent that isn't installed, one with a custom launch command, and one
   that can't run unattended.

Edge cases:
- Antigravity not installed: it is not listed in Review agent. A workflow
  that names it is refused with "… needs Antigravity, which isn't
  installed".
- Antigravity with a custom launch command (Settings → Agents): refused
  as for any other agent ("… with a custom launch command").
- A run whose review agent is Antigravity, reloaded by an **older build**
  sharing `~/.openorchestra`: the older parser rejects
  `agent: antigravity` in the run's blueprint snapshot and fails the run.
  This is accepted; Dev and release builds share state already.
- A relaunch of an Antigravity stage tab without a stage turn (the
  restart path's `--continue`, see `continue_next_agent` in
  `agent_restart.rs`) carries neither the unattended args nor the
  `--settings` trust. agy then shows its trust prompt again in that
  worktree, and the run waits on the user. That is the cost of writing no
  trust to disk. The implementer must read the factory's own relaunch
  paths (reload, stall recovery, Retry) and confirm which of them go
  through a `FirstTurn::Stage` (and so get the args) and which do not.
  The finding goes in the PR description; changing the restart path is not
  in scope.

## Approach

**`crates/factory/src/blueprint.rs`** (~line 535): add `"antigravity"` to
the stage `agent` allow-list. This is required, not optional:
`with_review_agent` writes the picked kind's name into the run's blueprint
snapshot, and `load_blueprint_snapshot` re-parses it on every load. Update
the error test that lists the allowed names, if one does.

**`crates/factory/src/edit.rs`**: add `AGY_EFFORTS = ["low", "medium",
"high", "xhigh", "max"]` and an `Some("antigravity")` arm in
`effort_levels`. The union for `other`/`None` is unchanged, since these
values are already in it.

**`crates/harness-app/src/workspace/factory.rs`**:
- `factory_supported`: add `AgentKind::Antigravity`. Rewrite its doc
  comment: it no longer means "takes `-- <prompt>`" but "the factory can
  hand it a stage turn" (see `first_prompt_args` below).
- `stage_flags`: for `AgentKind::Antigravity`, `--model m` when a model
  is set (and no `--effort`), else `--effort e` when an effort is set
  (Behavior 4). Say why in a comment.
- The start refusal string (~line 5631) as in Behavior 8.
- `review_agent_options`, `refusal_with`, `factory_offered` and
  `stage_agent` need no change beyond the predicate.

**`crates/agent-runtime`** (the launch rules live with each agent):
- `antigravity.rs`: a `pub(crate) const PROMPT_FLAG: &str = "-i"`, which
  replaces or aliases `task_context::ANTIGRAVITY_PROMPT_FLAG` (one
  definition).
- `lib.rs`: `pub fn first_prompt_args(kind, prompt) -> Option<Vec<String>>`.
  It returns `["--", prompt]` for Claude Code, Codex and pi,
  `["-i", prompt]` for Antigravity and `None` for the rest.
- `lib.rs`: `pub fn unattended_trust_args(kind, worktree_real_path) ->
  Vec<String>`. It returns `["--settings", "{\"trustedWorkspaces\":[<json
  string>]}"]` for Antigravity, built with `serde_json` so the path is
  escaped, and is empty for every other kind. Claude and Codex keep their
  config-file pre-trust in `factory_trust.rs`, which is not changed.
- `apply_task_context`: unchanged for plain tabs.

**`crates/harness-app/src/workspace/state.rs`**:
- `FirstTurn::apply` takes the kind. `Stage` uses
  `agent_runtime::first_prompt_args(kind, prompt)`. `Brief` and `Helper`
  keep `--` exactly as now; they are only used for kinds that
  `takes_first_prompt`, and that list is not widened here.
- In `AgentLaunchPrep::resolve`, a `Stage` first turn on Antigravity
  sets `HARNESS_TASK_CONTEXT` in the env but skips the context's `-i`
  arg. The stage prompt gains the "The task's context is in `<path>`."
  line when `context_path` is `Some`. Do this in one place, for example a
  small helper that returns the context handling for (kind, first turn),
  so the "one `-i`" rule is unit-testable without launching anything.
- The unattended branch: after `unattended_launch_args`, append
  `unattended_trust_args(&self.kind, &real_path(&self.path))`. Reuse
  `factory_trust`'s real-path helper, or move it somewhere shared.
  Antigravity's trust check compares real paths: `/tmp/x` showed as
  `/private/tmp/x`.
- Argument order for an unattended Antigravity stage: `[--dangerously-skip-permissions,
  --settings, <json>, --model, m | --effort, e, -i, <turn>]`. agy uses Go
  flag parsing, so every flag must come before the end of options.

**`crates/harness-app/src/workspace/workflow_edit.rs`**:
- `AGENT_CHOICES` gains `Some("antigravity")`, so the array grows to 6.
- `agent_label` gains "Antigravity".
- `model_cli` stays `None` for it. Adding a `ReviewCli::Antigravity`
  would also put Antigravity in the Review overview, which is out of scope.

**`CHANGELOG.md`**: one line under Unreleased → Added: "Antigravity can
review a factory run: pick it as the Review agent in New Task."

## Decisions

- **Which "review" surface:** the factory's review stage (New Task's
  Review agent picker, whose first entry is literally "Other agent").
  *Assumption.* The Review overview's one-shot reviewer (`ReviewCli`) is
  not changed. See Open questions.
- **Which agents:** Antigravity only in this change. The prompt delivery is
  made per-agent (`first_prompt_args`), so another agent is one arm plus its
  trust and flag rules. *Assumption.* See Open questions.
- **Antigravity as the task's own factory agent:** allowed. The factory
  drives every stage through the same launch, and `factory_supported`
  gates both uses. Splitting it would add a second predicate for no
  gain. *Assumption.*
- **Default "Other agent":** unchanged. It is Codex, or Claude Code on a
  Codex task. *Assumption.*
- **Workflow files may name `antigravity`:** yes. The parser must accept it
  for run snapshots anyway, and the editor offers it for consistency.
  *Assumption.*
- **Trust:** per launch, through `--settings` (verified with agy 1.5.25,
  below). There is no `factory_trust.rs` arm, no ledger and no sweep,
  because nothing persistent is written. *Decided from evidence.*
- **One `-i`:** the stage turn replaces the context opener. The context
  is passed by path inside the turn and in `HARNESS_TASK_CONTEXT`.
  *Decided from evidence* (`agy` rejects positional prompts; see below).
- **Effort values pass through unvalidated**, as for the other agents. agy
  tolerates unknown ones. *Decided from evidence.*
- **A model beats an effort on Antigravity:** only `--model` is passed
  when both are set, because agy discards a conflicting pair. *Decided
  from evidence.*
- **No persisted trust:** a relaunch without a stage turn meets the trust
  prompt again (Behavior, edge cases). This is accepted over writing to the
  owner's agy settings with a ledger and sweep. *Assumption.*
- **No Antigravity model catalog** in the workflow editor. *Assumption.*

Evidence gathered for this spec (agy 1.5.24/1.5.25, macOS, in throwaway
git folders on a private tmux socket):
- `agy -- "prompt"` exits with `Error: unexpected argument … Prompts are
  read only from -p/--print, -i/--prompt-interactive, or stdin`. So
  `-i` is the only interactive opener.
- `agy -i "Reply with the single word PINEAPPLE…"` answered PINEAPPLE
  and stayed open.
- A new folder shows "Do you trust the contents of this project?", also
  with `--dangerously-skip-permissions`.
- `--settings '{"trustedWorkspaces":["<real path>"]}'` skips that prompt.
  The owner's `settings.json` `trustedWorkspaces` was unchanged afterwards.
- `--model gemini-4-carbon-medium` alone and `--effort low` alone each
  took effect (shown in the status bar). `--effort minimal` printed
  `invalid --effort "minimal" (valid: low, medium, high, xhigh, max)` and
  went on with the default.
- `--model gemini-4-carbon-medium --effort low` printed `--model
  gemini-4-carbon-medium conflicts with --effort=low. Using "Gemini 4 Neon
  (High)" instead.` `--model no-such-model --effort low` printed
  `--effort is not supported for model "no-such-model". Using …` and also
  fell back to the default.
- The guarded path (answering Yes to the trust prompt, then the `-i`
  turn) was not run here: answering Yes would save the folder into the
  owner's agy settings.

## Validation

- [ ] `factory_supported(&AgentKind::Antigravity)` is true. The test at
      `factory.rs` (~10888) is updated, and OpenCode, Kimi, Grok and
      `Other` stay false.
- [ ] `review_agent_options` lists Antigravity when it is installed. The
      test `review_agent_options_lead_with_other_and_same` covers it.
- [ ] A blueprint with `agent: antigravity` parses. An unknown agent is
      still refused. A run snapshot whose `other` stage was rewritten to
      `antigravity` by `with_review_agent` loads again via
      `load_blueprint_snapshot` (test).
- [ ] `effort_levels(Some("antigravity"))` returns the five agy levels.
      The edit.rs effort tests are updated.
- [ ] `stage_flags` for Antigravity returns `["--model", "m"]` for
      (`Some("m")`, `Some("high")`) and for (`Some("m")`, `None`), and
      `["--effort", "high"]` for (`None`, `Some("high")`).
- [ ] `first_prompt_args` returns `--` for Claude Code, Codex and pi, `-i`
      for Antigravity and `None` for the rest.
- [ ] The resolved argv of an Antigravity stage launch has exactly one `-i`,
      for both a task with and a task without a context file. Its text is
      the launch line, plus the context pointer when there is a file. No arg
      starts with the task-context header. A unit test checks the
      argv-building helper, and the `state.rs` stage-turn tests cover the
      existing kinds unchanged.
- [ ] An unattended Antigravity stage's argv starts with
      `--dangerously-skip-permissions --settings {"trustedWorkspaces":[…]}`
      on the real path, has no `--mode accept-edits` and JSON-escapes a path
      containing `"` or `\` (test). Guarded launches carry no `--settings`.
- [ ] Guarded manual check: in a scratch folder the user agrees can be
      saved as trusted in agy's settings (or with the entry removed
      afterwards), a guarded stage argv shows the trust prompt. After
      answering Yes, agy runs the `-i` turn without retyping.
- [ ] The relaunch paths for a stage tab are listed in the PR description,
      with whether each carries the stage args and trust (Behavior, edge
      cases).
- [ ] Claude Code, Codex and pi stage launches are byte-for-byte unchanged
      (existing tests pass).
- [ ] The start refusal reads "Use Claude Code, Codex, pi or Antigravity."
- [ ] The workflow editor offers Antigravity in the Agent picker, with the
      five effort levels.
- [ ] Manual check: the exact argv of an unattended stage is run under a
      private tmux socket (`tmux -L <name>`) in a fresh scratch git folder.
      agy starts with no trust prompt, reads the prompt file and writes
      a `result.json`. If possible, also run the Ready PR workflow end to end
      in an isolated scratch app (see the project's scratch-app notes).
      Its review stage must run on Antigravity and the run must reach the
      next stage. Scratch HOME hides logins, so link `~/.gemini` in, and
      report it if agy still can't sign in there.
- [ ] `cargo test` and `cargo clippy` pass for `factory`, `agent-runtime`
      and `harness-app`. Build `harness-app` from its own directory. Don't
      run `cargo fmt` on `harness-app`.
- [ ] CHANGELOG.md has the Unreleased line.
