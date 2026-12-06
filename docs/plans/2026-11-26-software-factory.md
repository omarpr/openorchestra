# Software factory

Status: proposed on 2026-11-26 and built in milestones M1 to M6 (PR #32 and later). The code is in crates/factory and the factory_*.rs modules of harness-app; each milestone's design is in docs/superpowers/specs/.

Source for the default workflow: Ben Holmes, "How to build a software factory
you'll actually use" (Warp, 2026). It replaces the earlier draft
`openorchestra_workflow_factory_plan.md`.

Lines marked **(my call)** were decided by the author of this plan, not by the
project owner. They are proposals until confirmed.

## Intent

You hand openOrchestra an idea of any size, during the day or before bed, and
it carries the idea through to draft pull requests you would want to review:
researched, specified where it matters, implemented, verified on a running
app, and risk-rated. It runs by itself. It stops for you only where you said it
should, or where an agent says it cannot go on without you.

## Goals

- **A blueprint drives the work.** A run follows a staged workflow written as
  a file. The default blueprint is the article's: triage, spec, implement,
  handoff.
- **Autonomous by default.** A stage hands off to the next without a person.
  A stage pauses only if it is marked as needing approval.
- **Attended.** Every stage is a visible agent tab you can watch, type into or
  take over.
- **Fresh context per stage.** Each stage starts a new agent conversation and
  receives only its declared inputs.
- **Any size of idea.** Triage sizes the idea. A big one is planned and split
  into items that each run through the workflow.
- **Runs overnight.** A run survives prompts, usage limits, sleep and an app
  restart, and leaves a report of what happened.
- **Flexible placement.** Whether a run uses a worktree depends on what is
  going on. This plan reads that as: a run creates a worktree only when it
  needs one, and can run inside a task you already have **(my reading of the
  owner's words; see Placement)**.
- **Linear intake.** Labeled Linear issues become runs. No GitHub issue intake
  for now.

## Non-goals

- A cloud service, a webhook receiver, or a multi-user job queue.
- A sandbox of our own. Runs use local worktrees and the user's agent CLIs.
- An expression language or typed schemas in blueprints. Conditions and
  outputs are prose, as in the article.
- A foreman agent in the first version **(my call)**.
- Multi-repository runs in the first version **(my call)**.
- A CLI subcommand or local socket for starting runs from scripts. The
  earlier draft had one as its last phase. Linear intake covers the need, and
  a socket is new local attack surface **(my call)**.
- Merging pull requests. The factory never merges.

## Anti-goals

- **A slop cannon.** If the output is PRs nobody trusts enough to read, it has
  failed, however many it produces.
- **A black box.** If you cannot open a stage and see what the agent did and
  why the run went where it went, it has failed.
- **Run state in the repo's history.** A run never adds a tracked file to the
  project except what the work itself commits (the spec and the code).
- **A silent publish.** PRs are opened by the app, always as drafts, and only
  from a run the user started or an intake the user switched on.

## Constraints found in the code

- **The substrate is the terminal.** Agents are interactive CLIs in tmux panes
  (`oo-session` on Windows). There is no structured output channel, and status
  signals vary by agent (`fidelity_for` in `crates/agent-runtime/src/lib.rs`:
  Claude Code, Grok and OpenCode are exact; pi and Codex are best effort; Kimi
  and custom CLIs have none).
- **One agent per working directory.** Status and hooks are keyed by cwd, so
  two agents cannot share a worktree at the same time. Stages in one worktree
  run one after another.
- **A new agent tab starts a fresh conversation.** Continuing happens only on
  a restart of a missing agent (`continue_next_agent` in
  `crates/harness-app/src/workspace/state.rs`). Fresh context per stage needs
  no new mechanism.
- **A precedent for "the agent reports a result".** A2A gives agents helper
  scripts (`complete.sh`, `reject.sh`) and injects one-line messages into
  panes (`crates/harness-app/src/workspace/a2a.rs`).
- **The task folder exists.** `~/.openorchestra/tasks/<slug>/` already holds
  `brief.md` (the user's request) and `agent-context.md`. The coordinator
  already runs there as an agent that reads repos and edits none.
- **Task context is injected per agent kind** without writing into the project
  (`crates/agent-runtime/src/task_context.rs`).
- **PR creation is deliberate.** `Forge::create_pr` is documented as something
  only the user asks for (`crates/forge/src/lib.rs`). `CreatePrRequest.base`
  allows a PR on top of another branch.
- **Committed config is trust-gated.** `HookTrust` fingerprints a repo's
  committed hooks and scripts before they run
  (`crates/worktrees/src/hooks.rs`).
- **Launch flags differ by agent.** Claude Code and Grok launch with
  `--permission-mode auto`. Codex launches with `--sandbox workspace-write
  --ask-for-approval on-request`: it can stop and ask, and it cannot write
  outside the worktree. pi, OpenCode and Kimi launch with no flags. User
  command overrides are free-form lines.
- **A task always has a worktree today.** `Task.members` is never empty. A
  run that is triaged before any worktree exists is a new kind of task.
- **Keep-awake exists but is tied to phone sharing** (`caffeinate` in
  `crates/remote/src/keepawake.rs`, `os_compat::power` on Windows).
- **Local secrets are files today.** The A2A broker key is in
  `credentials.json` in the task folder, and phone pairing keeps only hashes
  in `remote.json` with mode 0600. No third-party credential is stored yet.
- **The app calls the network only when asked.** The update check calls
  GitHub's API on the user's action, never in the background
  (`crates/harness-app/src/update_check.rs`).
- **Windows is in beta.** Anything new must work without tmux.

## Approaches

### How a stage reports that it is done

1. **A helper that writes a result file (picked, my call).** Each stage gets
   helper scripts. The agent calls one to finish, and the app watches for the
   file. It works when the app is closed: tmux keeps the agent running and
   the result waits on disk. Where the file goes is open: Codex's sandbox
   cannot write under `~/.openorchestra`. The choices are a git-excluded path
   in the worktree, as `.harness/status.json` is today, or an extra writable
   folder granted to the agent. Milestone 1 settles it.
2. A helper that calls a local HTTP endpoint, as the A2A broker does. Rejected
   for this: the result is lost if the app is not running when the stage ends.
3. Inferring completion from the agent's status signal. Rejected: three agent
   kinds have best-effort or no signal, and "finished a turn" is not "finished
   the stage".

### How the workflow is defined

1. **A blueprint file in the article's format (picked).** Prose inputs,
   outputs and `when` conditions. The stage's agent picks the next stage from
   the listed ones; the app checks the pick is on the list. "Default workflow"
   implies others, so the file is part of the first version.
2. The earlier draft's typed outputs and `when: "needs_spec == true"`
   expressions. Rejected: it needs an expression language and buys little,
   since an agent fills the values either way.
3. One pipeline hardcoded in Rust. Rejected once the conditions became prose:
   the file format is no longer the expensive part.

### How a big idea's items run

1. A loop inside one run, ending in one PR. Rejected as the default: it needs
   a loop construct in the blueprint and produces the large PR the article
   warns about.
2. **A chain of child runs (picked, my call).** Each item is its own run
   through the same blueprint, branching from the item before it, with its own
   draft PR on top of the previous one.
3. Parallel child runs, each from the main branch. Kept for later, only for
   items the planner marks independent: branches from one idea can conflict
   when they meet, and nobody is awake to resolve that.

## Design

### Blueprint

- **Format.** YAML, with the article's field names (`start`, `stages`,
  `worker`, `inputs`, `outputs`, `prompt`, `to`, `when`), so a blueprint
  written for the article's examples reads here with little change
  **(my call; hooks use TOML, and the builder may argue for it)**.
- **Layers.** A built-in default ships in the app. A user copy in
  `~/.openorchestra/factory/` overrides it. A repo's committed
  `.openorchestra/factory/blueprint.yaml` and `stages/*.md` override both,
  once trusted.
- **Trust.** Committed blueprints and stage prompts go through the same
  fingerprint approval as hooks. Until approved, the run uses the user or
  built-in blueprint and the UI says so.
- **Two additions to the article's format (my calls):**
  - `approval: true` on a stage: pause after it, before the next one starts.
  - A `split` transition on a planning stage: each item in its output becomes
    a child run that starts at a named stage.

### Default blueprint

```text
request
   │
   ▼
 triage ──(answer only, or unclear)──────────────────────► handoff
   │
   ├─(change, no spec needed)────────────────► implement ─► handoff
   │
   └─(spec needed, or idea is big)─► spec ◄─┐
                                      │ ▲    │ feedback
                          [approval]  │ └────┘
                                      │
                                      ├─(fits one PR)──► implement ─► handoff
                                      │
                                      └─(big)─► plan ─► split: one child run
                                                        per item, in a chain,
                                                        each starting at
                                                        implement
```

- **triage** researches the request and reports `goal`, `complexity`, and
  whether a spec is needed. It is the only router.
- **spec** writes the product behavior, the technical approach and a
  validation checklist, committed as a file on the task branch **(my call;
  the article commits it as a draft PR)**. It is the one stage the default
  blueprint marks `approval: true`. With approval off, it records its
  assumptions in `decisions` and carries on.
- **plan** (new, not in the article) turns an approved spec into an ordered
  list of items. Each item is a self-contained request with its own
  validation checklist.
- **implement** makes the change, commits it, and runs static checks and the
  repo's verification and merge-risk skills. It hands back a PR title, a body
  and its proof files. The app then pushes the branch and opens the draft PR
  through `Forge::create_pr` with `draft: true` and the right base branch
  **(my call; in the article the agent opens the PR itself)**. This makes
  "drafts only" a rule the app enforces, not a line in a prompt, and it does
  not depend on an agent being allowed to push.
- **handoff** is performed by the app, not an agent **(my call)**: it writes
  the run summary, raises the notification, and writes back to Linear when
  the run came from there. The `worker` field stays in the format so a
  foreman agent can be added.

### Runs

- **A run belongs to a task.** Its state lives in
  `~/.openorchestra/tasks/<slug>/factory/`: the run record, and per stage the
  inputs it was given and the result it returned. The app copies each result
  there from wherever the helper wrote it.
- **Starting a stage.** The app opens a new agent tab, injects the stage
  prompt and inputs the way task context is injected today, and points the
  agent at its helpers.
- **Finishing a stage.** The agent calls one of three helpers:
  - *done*, with its outputs and the next stage it picked;
  - *ask*, with a question, which parks the run as "needs you";
  - *fail*, with a reason.
- **Checking a result.** The app checks that the next stage is one the
  blueprint lists and that each named output is present. On a bad result it
  sends one correction into the pane. A second bad result fails the run.
- **A stage that stops without reporting.** The app nudges once, restarts the
  stage once, then marks it failed.
- **Which agents can be workers.** Only kinds with a status signal, so a
  stopped stage can be noticed **(my call; the builder sets the list)**.

### Approvals

- A stage marked `approval: true` pauses when it finishes. You see its outputs
  and choose **Approve** or **Send feedback**. Feedback reruns the same stage
  with your text as an extra input, on the same branch.
- The start dialog lists the stages with a tick each, preset from the
  blueprint, so you can change the marks for one run.
- An agent can park a run with *ask* at any stage, marked or not.
- A parked run does not hold up other runs.

### Placement

- **Triage runs in the task folder**, as the coordinator does: it reads the
  repo and edits nothing. A question that needs only an answer never creates
  a worktree **(my call)**.
- **A worktree is created when a run first routes to spec or implement.**
- **A run can start inside an existing task** and use its worktree and branch.
- **Chained items** build on each other. Whether an item reuses the previous
  item's worktree or gets its own is left to the milestone 3 design. The
  constraint is that a task member has one branch today and PR badges are
  keyed by branch.

### Big ideas

- The planner's items are queued as child runs of the idea, in order.
- Each child's draft PR is opened on top of the previous child's branch, so
  you review a stack of small PRs, each with its own proof and risk verdict
  **(my call; the alternative is one PR with a commit per item)**.
- When an item fails or parks, the items after it park too. Other ideas keep
  running.

### Running unattended

- **No-prompt launch.** Factory stages use an unattended flag set per agent
  kind. Codex needs one; pi, OpenCode and Kimi need checking.
- **Usage limits.** A stage that hits its plan limit parks as "waiting on
  limit" and is retried later. Switching to another agent kind is optional.
  How a limit is detected is open.
- **Keep-awake.** The app holds the existing keep-awake while any run is
  active.
- **Restart.** On launch the app reconciles each run with its tmux session
  and result files, and carries on.
- **A cap on active runs**, default 3 **(my call)**.

### What you see

- The task tile shows the stages as chips with the current one lit, and a
  "needs you" state that reuses the waiting pill and notifications.
- A Factory view lists every run. It is the morning report:

```text
FACTORY                                                    3 running · cap 3

NEEDS YOU (2)
  Team billing            spec ready for approval          [Open] [Approve]
  Expand/collapse folders question from triage             [Open]

DONE (4)
  CSV export for reports  PR #212 draft · risk low  · proof ✓
  Fix sidebar overflow    PR #213 draft · risk low  · proof ✓
  Rate limit middleware   PR #214 draft · risk HIGH · no e2e proof
  "How does auth refresh?" answered, no change

FAILED (1)
  Offline sync            implement stopped twice          [Open] [Retry]

WAITING (1)
  Dark mode pass          waiting on usage limit, retry 06:10
```

- Opening a run shows its graph: the blueprint's stages as nodes and its
  routes as edges, with the path this run took drawn over it. The current
  stage is lit. Each node lists its attempts with their corrections, nudges
  and outcome, and opens that attempt's tab, prompt and result. The graph is
  drawn from the blueprint and `run.json`, so it works for any blueprint, not
  just the default one.
- An answer-only run shows its answer here. Today it appears only in the
  finish notification and is lost when that closes.
- Stage tabs say what they serve: `triage · codex`, `implement · claude`. A
  tab whose attempt is over is marked done, and it stops holding the task's
  waiting pill.
- **Workflow editor.** The blueprint is edited in the same graph: add or
  remove stages, draw routes, set approval marks, the worker, each stage's
  agent, model and effort, and each stage's inputs and outputs, and open a stage's prompt. It saves the YAML file the
  runner already reads, and validates it as the loader does. It reuses the
  run graph, so it comes after the Factory view.

### Verification and merge risk

- **Verification skill.** The app scaffolds a per-repo UI verification skill
  from a template: how to start the app, walk the path, record proof, and a
  list of gotchas the agents add to.
- **Proof in the PR.** `gh pr create` and `gh pr edit` take `--attach` for
  images and video (checked on gh 2.106.0). The app passes the stage's proof
  files that way. Preflight checks the installed `gh` supports it.
- **Merge-risk skill.** Warp publishes one covering alignment, impact,
  verification, rollback cost and error detection. Confirm its licence before
  bundling it in this GPL repo; otherwise point users at its installer.
- **Risk badge.** The verdict from the run shows on the task tile and in the
  Factory view.
- **Independent review.** The implementer rating its own work is a first
  pass. A separate clean-context review stage, built on Review Overview,
  comes in milestone 5. Whether the PR opens before or after it is decided in
  that design.
- **Devices.** Two runs verifying UI at once can fight over one simulator.
  This depends on the "give each task its own simulator" item in
  `docs/TODO.md`.

### Linear intake

- The app polls Linear's GraphQL API with a personal API key and a label
  filter, and queues each new matching issue as a run. The issue's title,
  body and links are the request, verbatim.
- The handoff writes back to the issue: the PR link, or the questions.
- **It is opt-in and off by default.** This is the first feature where the
  app calls a cloud service in the background. The UI says so and the
  README's local-only wording gets a caveat.
- **The key is the first third-party credential the app holds.** It goes in
  the macOS Keychain and the Windows Credential Manager **(my call; the
  alternative is a 0600 file, as the app's own keys are kept today)**.
- **Issue text is input from other people**, handed to agents that run
  without permission prompts. Intake accepts only issues from an allowed list
  of authors, and stage prompts treat the text as data.
- Webhooks are out: they need a URL Linear can reach.

## Milestones

Each one is its own design, plan and PR.

1. **Stage runner.** The blueprint reader, the run record, the three helpers,
   stage start and finish, the app opening the draft PR, and the default
   blueprint without `plan`.
   *Done when* one small request goes from triage to a draft PR with the
   stages handing off by themselves, once with Claude Code as the worker and
   once with Codex. Codex is named because its sandbox is what the result
   helper has to get through. Answering a permission prompt by hand is
   allowed here; removing those is milestone 4.
2. **Approvals and the Factory view.** Approval marks, feedback reruns, the
   start dialog, stage chips, the run list, the per-run graph with
   drill-down into each stage's attempts, and stage-labelled tabs.
   *Done when* a request that needs a spec parks, you approve it from the
   list, and it finishes, with the graph showing the path it took.
   The workflow editor follows as its own milestone after this one.
   **Done 2026-11-27.** Design and plan:
   `docs/superpowers/specs/2026-11-26-factory-m2-factory-view-design.md`,
   `docs/superpowers/plans/2026-11-26-factory-m2-factory-view.md`, then the
   owner's redesign in `docs/superpowers/plans/2026-11-27-factory-view-redesign.md`.
   Checked live: the owner's own runs on bible-adventures went through spec
   with a feedback rerun to draft PRs, and a scratch-app run on the sandbox
   covered an agent's question answered in place, a fresh attempt when the
   agent was gone, open-question cards (a changed answer offers Send
   answers), approval from the record, drafts kept across leaving the view,
   ⌘W/⌘T with the view open, stage tabs (`✓ Codex · spec`), the breathing
   border, and a draft PR with the graph showing both loops. Fixed on the
   way: the handoff reading a new PR through GitHub search (6f027cf),
   approved answers not reaching later stages (1c87279), and a half-removed
   worktree blocking its task's delete (ec31a58).
   *Follow-ups:* before milestone 3, move the board load, lock probes and
   prompt stats off the UI thread and stop recomputing the sidebar's factory
   summary and graph layout every frame. For milestone 4: corrections and
   nudges without tmux, and a failed correction or nudge send currently
   stalls the run as unreachable. The conductor covering the stage record's
   Approve / Send answers buttons was fixed after the check (b4c0176): the
   record scrolls its controls clear of him.
2b. **The "Request to Ready PR" workflow** (added by the owner on
   2026-11-27; it comes right after milestone 2, before the workflow editor).
   A second built-in workflow next to "Request to PR" (the renamed default):
   triage → spec → implement → self-review (by a different agent, fresh
   context) → code-review fixes (optional; loops back to self-review until
   it passes) → create PR (draft) → monitor CI → CI fixes (optional; loops
   back to monitor CI until it is green) → handoff. It needs: choosing a
   workflow when starting a run; an app-run "create PR" stage mid-run
   instead of only at the handoff; an app-run CI watch built on the forge's
   existing branch checks; review and fix loops with a cap; optional stages
   skipped when there is nothing to fix. It pulls the independent review
   stage forward from milestone 5.
   **Agent and model per stage** (added by the owner on 2026-11-27): a stage
   may name the agent that runs it, its model and its reasoning effort, e.g.
   `agent: codex`, `model: <name>`, `effort: high`; any left out uses the
   task's agent and that agent's defaults, so two stages on the same agent
   can still differ in model or effort. Model and effort are passed with
   each agent kind's own launch flags; an agent kind with no effort setting
   ignores `effort`, and the stage record says so.
   Starting a run checks that every named agent is supported and installed,
   and refuses with a note naming the stage and agent otherwise **(my call)**.
   The run's saved workflow keeps the choice; stage tabs, graph boxes and the
   stage record show the stage's own agent. In "Request to Ready PR" the
   self-review stage runs on **the other agent** (`agent: other`: Codex, or
   Claude Code when the task runs on Codex; the owner's choice), so the
   reviewer is always a different agent from the implementer. The workflow editor milestone
   adds choosing the agent, model and effort per stage in the graph.
   *Done when* a request runs through review, a fix round, a draft PR and a
   red-then-green CI, and hands off a PR that is reviewed and passing; the
   review stage ran on Codex while implement ran on the task's agent.
   **Built 2026-11-27.** Design and plan:
   `docs/superpowers/specs/2026-11-27-factory-2b-request-to-ready-pr-design.md`,
   `docs/superpowers/plans/2026-11-27-factory-2b-request-to-ready-pr.md`.
   Checked live on the sandbox repo, which now has a CI workflow (unit tests
   and a README-flags check). Run 1, a Claude task: self_review ran on Codex
   with `-c model_reasoning_effort="high"`; monitor_ci waited for the pushed
   commit, saw both checks pass, and the handoff marked
   omarpr/oo-factory-sandbox#2 ready for review. Run 2 went red on the docs
   check; ci_fixes got each check with its link and the failure log, and the
   PR (#3) stayed a draft. Fixed on the way: the run list called a ready PR a
   draft (1d1c795). *Not yet seen live:* a review-fix round, green after a CI
   fix, and an app restart, Stop or Retry while CI is being watched (all
   unit-tested). *Follow-ups:* a stalled `git push` before the watch starts
   leaves monitor_ci running until Stop (milestone 4); the watch shows no
   progress in the Factory view while it waits; the pre-start agent check
   ignores Settings' "enabled"; the graph needs sideways scrolling for nine
   stages on a laptop-width window.
2c. **The workflow editor.** **Built 2026-11-27.** Design and plan:
   `docs/superpowers/specs/2026-11-27-factory-workflow-editor-design.md`,
   `docs/superpowers/plans/2026-11-27-factory-workflow-editor.md`. A
   Workflows page under Factories: built-ins read-only with Duplicate (owner's
   choice B), its own page with a side panel (mockup B), the panel edits and
   the graph previews (approach 1). Saves as a folder (YAML + `stages/*.md`) by
   swapping in a complete new folder, keeping any other files the folder holds;
   lossless drafts (written on quit too); Delete moves to `factory/deleted/`.
   Checked live in the scratch app: duplicate, edit effort and approval, add and
   delete a stage, Save, New Task picks the copy up, the run's snapshot carries
   the edits, a draft survives a quit. Polished after the owner found it
   cramped (wider panel, full-size graph, larger fields), and New Task gained a
   second step for the workflow and approvals of a factory run (owner's choice
   A). *Follow-ups:* a hand-made non-prompt `stages/*.md` is dropped on Save;
   + Stage after an Open PR stage adds a second route (an error you fix by
   hand); the prompt box's height doesn't follow a window resize until the
   stage is reselected; screenshots of the polished screens still to be taken
   with the owner.
3. **Planner and queue.** The `plan` stage, `split`, child runs in a chain,
   stacked PRs, and the cap on active runs.
   *Done when* a big idea produces a stack of draft PRs and a failed item
   parks the ones after it.
   **Done 2026-11-28.** Design and plan:
   `docs/superpowers/specs/2026-11-27-factory-m3-planner-and-queue-design.md`,
   `docs/superpowers/plans/2026-11-27-factory-m3-planner-and-queue.md`.
   Checked live in the scratch app on the sandbox: spec → plan → three items
   with the right bases; stacked draft PRs #4–#6 with "Part k of 3" and
   links; closing item 2's tab parked it and held item 3; Retry finished the
   chain; a squash-merge of #4 plus Restack retargeted #5 to main and rebased
   #6, keeping a GitHub suggestion commit; cap 1 queued a second run "1st in
   line" and started it when the first finished; a restart rebuilt every run.
   Ten live findings were fixed (9f3ec3d) and rechecked. Added on the way at
   the owner's request: one Open task button, task worktrees shown only under
   TASKS, images reaching agents as worktree copies, the running-attempt
   card, a stalled run resuming once its agent works again.
   Rulings worth keeping: the cap counts Running only, and a run waiting on
   CI takes no slot; the queue gates new launches, not answers or
   corrections to an open agent; Stop on an idea fails it "stopped by you";
   an unapproved plan never builds (orphan items from a half-saved split are
   removed); Restack fetches once, pushes with an explicit-sha lease, and
   stops with a note rather than replay anything it can't place, using the
   cut point each item records (`cut_from`); its network commands run under
   per-command deadlines in their own process group.
   *Not seen live:* the plan approval card's numbered items, Stop and Retry
   on a whole idea, quitting with a run queued, a CI wait not taking a slot,
   the manual Push refusal. *Follow-ups:* Restack stops at every GitHub
   "Update branch" on a stacked PR until it is rebased by hand; a stacked PR
   merged into the item below is read as merged into main; the Factory view
   is crowded (declutter and confirmation popovers parked).
4. **Unattended hardening.** No-prompt launch per agent, usage limits,
   keep-awake, and resume after an app restart.
   *Done when* a queue of requests runs through a night, including a forced
   app restart, and the morning report matches what happened.
   **Built 2026-11-29.** Design and plan:
   `docs/superpowers/specs/2026-11-29-factory-m4-unattended-design.md`,
   `docs/superpowers/plans/2026-11-29-factory-m4-unattended.md`; commits
   ed663be..f113925. The owner's choices: permissions per workflow (Guarded
   by default, Unattended opt-in), wait out a usage limit and continue in the
   same agent, an agent resolves rebase conflicts in the catch-up step, stop
   detection from the agent's signal plus its screen, and trust plus the
   bypass prompt pre-accepted for unattended runs only.
   Checked live in the scratch app on the sandbox: the unattended copy and
   its warnings; pre-trust written to the scratch home's `~/.claude.json`;
   keep-awake held while the run worked and released on quit and on
   completion; a conflicting commit on main kept by sync_base, merged by
   resolve_conflicts, and sync_base 2 up to date; a quit mid-create_pr
   parked "cut short when openOrchestra quit", and Retry ran to green CI and
   marked #8 ready; the morning summary line live.
   Rulings worth keeping: Claude's bypass prompt is skipped per launch with
   `--settings`, never in the owner's global settings; Codex unattended gets
   `--sandbox workspace-write --ask-for-approval never` with writable roots
   limited to its own worktree's git dir and the shared objects/refs/logs;
   every factory git and gh command first checks the worktree is linked to
   the repo (GitLink) and runs nothing otherwise; trust-file writes re-check
   the file and never overwrite `untrusted` or a file they can't parse;
   nothing is typed into a working or waiting agent; a third limit with no
   result in between parks the run; limited runs continue only as slots
   free; Failed runs since the last look count as "needs you"; only network
   git and gh calls have deadlines (push 300 s, fetch and gh 60 s).
   *Not seen live:* a real usage limit, Codex as an unattended implementer,
   a restart during resolve_conflicts itself, and the full overnight queue
   this milestone's *Done when* names. *Follow-ups:* the owner's Codex
   `approvals_reviewer = "auto_review"` approves sandbox escapes when no
   policy is passed (the factory passes "never ask"); residual minors in the
   limit path (an Enter after a menu pick dropped when the agent reports
   working, a held nudge typed at the next idle, "Continue now" silent while
   the cap is full, a fresh continue not slot-gated).
5. **Verification and risk.** Skill templates, proof in the PR, the risk
   badge, and the independent review stage.
   *Done when* every factory PR carries visual proof, impact and rollback
   cost, and the review stage's verdict can differ from the implementer's.
6. **Linear intake.** Polling, the key, the author allow-list, and write-back.
   *Done when* labeling an issue in Linear produces a run, and the issue gets
   the PR link.

Linear intake can move up to third. It needs the runner, plus the queue and
the cap on active runs, which would then be built with it and not with the
planner.

## Open questions

- **Stack or single PR for a big idea.** This plan assumes a stack.
- **Where the result helper writes**, given Codex's sandbox. See Approaches.
- **How A2A's helpers get through Codex's sandbox today.** Not checked; the
  answer may settle the point above.
- **Worktree reuse for chained items.** See Placement.
- **How a usage limit is detected** per agent kind. Settled in milestone 4:
  the agent's signal plus a per-agent table of screen texts.
- **Rate limits for Linear personal keys.** The figure found was from a
  third-party page.
- **Licence of Warp's merge-risk skill.** One listing says MIT for the
  repository; not confirmed against its LICENSE file.
- **pi, OpenCode and Kimi with no launch flags:** whether they can stop on a
  permission prompt.

## Verification

- Unit tests for blueprint parsing, result checking, routing, and the run
  state machine, in the headless crates so they run on Linux and Windows CI.
- `cargo test` in both the repo root and `crates/harness-app`.
- A visual check of each milestone in an isolated scratch app bundle.
- Milestone 4's overnight run is a real one, not a simulation.
