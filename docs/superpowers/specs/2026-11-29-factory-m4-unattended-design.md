# Factory milestone 4: running unattended

Status: design, 2026-11-29. Follows milestone 3 (planner and queue) on
`feat/software-factory`. Umbrella plan: `docs/plans/2026-11-26-software-factory.md`
→ "Running unattended", Milestones → 4.

Lines marked **(my call)** were decided by the author, not the owner. The
owner chose, on 2026-11-29:

- the permission level is **set per workflow** (choice C);
- a usage limit makes the run **wait for the reset and continue in the same
  agent** (choice A);
- a rebase conflict during a run's catch-up step is **resolved by an agent**
  (choice A);
- why an agent stopped is told by **its own signals plus a table of known
  screen texts** (choice C);
- under `unattended`, the factory **pre-accepts the one-time folder-trust and
  bypass-mode prompts** for each new worktree (choice A).

## Intent

The owner queues requests in the evening and reads the result in the
morning. Today a run that meets something it can't handle sits stuck until
someone looks. Yesterday's live check met four such cases in one session:
- an expired Claude login;
- an expired Codex login;
- a trust prompt;
- a permission prompt.

Milestone 4 makes every run end the night in one of two ways:
- finished;
- parked with a clear, specific reason, while the queue moves on to other
  work.

## Goals

- A per-workflow **permission level**: `guarded` (today's flags, the default)
  or `unattended` (no prompts inside the worktree).
- **No waiting on a prompt.** Under `guarded`, an agent that stops to ask
  parks its run at once with the reason, and the queue moves on.
- **Usage limits** are detected, with their reset time when the agent shows
  one. The run waits and then continues in the same agent.
- **Logins** that expired or are missing are detected and named, the run
  parks, and the owner is notified.
- **Rebase conflicts** in a run's catch-up step are handed to an agent stage.
- **Keep-awake** while factory work is pending.
- **Restart** keeps every state, including a limit's reset time.
- A **morning summary** in the Factory view.
- Two logged follow-ups:
  - a push or fetch that hangs gets a deadline;
  - a nudge or correction that fails to send no longer leaves the run stuck
    as "unreachable".

## Non-goals

- Switching to another agent when one hits its limit.
- Nudges and corrections without tmux (Windows work).
- An agent resolving conflicts inside Restack. Restack rewrites published
  branches, so it keeps stopping for the owner.
- The rarer stacked-PR cases:
  - a PR k merged into item k−1's branch;
  - "Update branch" making Restack stop.
- Signing in for the owner, or copying credentials.

## Anti-goals

- **A false park.** A screen text alone must never park an agent that is
  working. The agent's own signals say it has stopped; the screen only says
  why.
- **A silent overnight hang.** Every wait (limit, CI, push, fetch, prompt)
  has a deadline or a named reason the owner can see.
- **Unattended by default.** No workflow, built-in or copy, is `unattended`
  unless the owner sets it.
- **A runaway retry loop.** A limit that comes back after the reset is
  handled once more, and then the run parks.

## Approaches (detection: owner picked C)

- **A. Read the agent's screen only.** One table of texts per agent. It works
  for every agent alike, but it breaks on wording changes and can fire while
  the agent works.
- **B. The agents' own signals only:** the hooks and status files status-watch
  reads today (running, waiting, idle). They are robust where they exist, but
  no agent reports "limit reached" or "logged out" through them.
- **C, picked: both.** The signals decide *that* an agent has stopped
  (waiting, idle, or never started). The screen table decides *why*. A stop
  with no known text falls back to today's stall handling.

## Permission level

- A new workflow key `permissions: guarded | unattended`, optional and
  defaulting to `guarded`. Old workflows and runs load unchanged. Each run's
  snapshot keeps it.
- **guarded:** today's launch flags exactly.
- **unattended:** each agent kind's own no-prompt flags, stated in one place
  per kind:
  - Claude Code: `--permission-mode bypassPermissions`, or
    `--dangerously-skip-permissions` if the installed CLI only takes that;
    the builder checks with `claude --help`.
  - Codex: `--sandbox workspace-write --ask-for-approval never`. Writes stay
    limited to the worktree. Network access follows Codex's own default
    **(my call: don't widen it)**.
    - The builder first checks whether this mode can commit from a linked
      worktree, whose git data lives outside it, in the main repo's
      `.git/worktrees/…`.
    - If it can't, `unattended` also makes that repo's git directory
      (`--git-common-dir`) writable, through Codex's writable-roots setting,
      and nothing else **(my call)**.
  - Grok, pi, OpenCode and Kimi: the builder checks each CLI's help. A kind
    with no such flag is refused for `unattended` at run start, with a note
    naming the stage and agent, the same way an unsupported agent is refused
    today.
- **Pre-accepting under `unattended` (owner's choice).** Before a stage's
  agent starts in a worktree, the app records that worktree as trusted in the
  agent's own config. For Claude Code that's the project entry's
  trust-accepted flag in its user config; for Codex, its trusted-projects
  setting. Once per agent, it also accepts Claude Code's one-time
  bypass-mode warning.
  - Write each file safely: read, change only those keys, write to a temp
    file and rename. If the file can't be parsed, skip the write and let the
    prompt park the run, rather than risk the owner's config.
  - Under `guarded`, nothing is pre-accepted.
- The workflow editor gets a "Permissions" control on the workflow. On
  `unattended` it warns: "Agents run any command on this Mac without asking,
  and each run's folder is trusted automatically." Claude Code under
  `unattended` isn't confined to the worktree, which matches what the owner
  picked. New Task step 2 shows the level of the chosen workflow.
- The run record shows the level.

## Why an agent stopped

- **When to look.** The tick reads the tab's visible screen text, from the
  app's own terminal model or `capture-pane` where that's how the tab is
  backed, only when one of these holds:
  - the agent's signal is waiting, idle, or never reported;
  - **(my call)** it reports running but shows no hook activity and no
    screen change for 10 minutes. Codex keeps "running" during a permission
    prompt, and a limit or login error can end a turn without a stop hook.
- **Nothing is typed into a waiting agent.** A nudge into a numbered menu
  could pick an option. A waiting or quiet agent whose screen matches nothing
  parks after 10 minutes as "<stage> is waiting on something openOrchestra
  doesn't recognise; check its tab" **(my call)**.
- **The table:** one table per agent kind maps texts (case-insensitive
  substrings or simple patterns) to a cause. Each entry has a unit test with
  the real text, recorded from the CLI. Causes:
  - **Login.** Examples: Claude Code "Please run /login" and "Login expired";
    Codex "Sign in with ChatGPT" and "Welcome to Codex". The run parks with
    "<Agent> isn't signed in on this Mac; sign in in its tab, then Retry" and
    notifies the owner. The run counts as needing the owner. It holds no
    queue slot. While any run is parked on a login for agent X, queued runs
    whose next stage is on X stay queued, as for a limit **(my call)**. The
    hold ends when that run is running again, after the stall-resume, or is
    retried or stopped.
  - **Usage limit.** Examples: Claude Code "hit your limit · resets 10:20am"
    and Codex's usage-limit message. The reset time is parsed when the text
    gives one: a time of day with an optional zone, or "in N hours/minutes".
    → see "Usage limits".
  - **Permission prompt** (guarded only). Examples: Claude's numbered "Allow …?"
    menu and Codex's approval request. The run parks with
    "<stage> stopped to ask for permission: <first line of the prompt>",
    notifies, and the queue moves on.
  - **Trust prompt** ("Is this a directory you trust?"): parked like a
    permission prompt.
- An idle agent whose screen matches nothing keeps today's behaviour: a
  nudge, then a park as stalled.
- **The starting texts** are the ones seen in the 2026-11-28 live check:
  - Claude Code: "Login expired · Please run /login", plus its "Read outside
    the working directories" permission menu and the "Is this a directory
    you trust?" trust prompt;
  - Codex: "Welcome to Codex … Sign in with ChatGPT";
  - usage limits: the limit wording ("hit your limit", "resets 10:20am
    (America/New_York)").

  The builder adds each agent's current wording from its CLI where it can.
- The stalled-resume fix from milestone 3 still applies to every one of
  these. Once the owner signs in or answers in the tab and the agent reports
  working, the run is running again.

## Usage limits

- A new run state **`Limited { agent, until }`**. `until` is the parsed reset
  time, or "now + 60 minutes" when none was shown **(my call)**. It's saved
  in `run.json`, so a restart keeps it.
- It doesn't count toward the cap. It isn't "needs you".
- **Holding the agent:** while any run is `Limited` on agent X, queued runs
  whose next stage runs on X stay queued. Runs on other agents start as
  usual. A run whose next stage is on X but is already running is
  unaffected.
- **At `until`** (checked by the tick, plus one minute of slack): the
  factory reads the screen first. If the limit is shown as a numbered menu,
  it picks the option that waits or continues rather than one that upgrades.
  Otherwise it types `continue` into the same tab, using the same path as a
  nudge. The run is then `Running` again. If the agent's tab or process is
  gone, the stage gets a fresh attempt (as Retry does).
- **Limit again:** if the agent shows a limit again within 10 minutes of the
  continue, the run waits once more, until the new reset. A third limit in a
  row parks it as "Needs you · <agent> is still at its usage limit"
  **(my call)**.
- **The Factory view** shows the run in a "Waiting on limit" group with
  "until 10:20am". The run header offers "Continue now".

## Rebase conflicts during a run's catch-up step

- `sync_base` gains a second route, **`conflict`**, in **Request to Ready PR**
  (Request to PR has no catch-up step and is unchanged), to a new agent stage
  **`resolve_conflicts`**. The stage:
  - runs on the task's agent;
  - has a max of 2 rounds, like the other fix loops;
  - has no approval.

  It shows in the graph and the workflow editor like any stage.
- **On a conflict,** sync_base no longer aborts the rebase. It leaves the
  rebase stopped with the conflicting files in place and routes to
  `resolve_conflicts`. Its input names the base, the files, and the git state.
- **The stage's prompt:**
  - resolve each conflict, keeping both sides' intent;
  - run the repository's checks;
  - `git add` the files and finish the rebase (`git rebase --continue`, in a
    loop until it's done);
  - never push;
  - write the result.

  If it can't finish, it aborts the rebase (`git rebase --abort`) and fails
  with a reason. The worktree is then clean, as today.
- **After the stage,** the route goes back to `sync_base`, which sees the
  branch up to date and moves on to `create_pr`.
- **The fallback:** a workflow without a `conflict` route keeps today's
  behaviour: abort and fail with the conflict note. That covers copies made
  before this change.
- An item's cut point (R29) is set to the base after the rebase finishes,
  as sync_base does today.
- Restack is unchanged: a conflict stops it with its note.

## Keep-awake

- The app holds keep-awake (`caffeinate` on macOS, `os_compat::power` on
  Windows, the same mechanisms as phone sharing) while any factory run is
  `Running`, `Queued` or `Limited`. It lets go when none is.
- It shares the holder with phone sharing, so either one keeps the Mac
  awake.
- Settings → Factory gets "Keep this Mac awake while factory runs are
  pending", on by default **(my call)**.

## Restart

- Every new state and field (`Limited`, `until`, the permission level, the
  conflict stage) is in `run.json` or the snapshot, with `#[serde(default)]`.
- A `Limited` run whose `until` has passed during the restart is continued
  by the first tick. Its tab is reattached if it survived, and otherwise the
  stage gets a fresh attempt.
- A run parked on a login or prompt stays parked. Its note survives.
- **A reloaded stage.** When its agent is still sitting on a prompt or a
  login screen after the restart, the app reads the screen before deciding
  the agent exited. Today that case parks as "exited". It now parks with the
  real reason.

## The morning summary

- The Factory view's header gets one line:
  "Since 11:02pm: 4 done · 1 needs you · 1 waiting on limit (until 10:20am) ·
  2 running".
- "Since" is the last time the owner had the Factory view open **(my call)**,
  stored in prefs. Each count links to its group.

## Follow-ups folded in

- **Push, fetch and `gh` deadlines.** Every app-run push, fetch and `gh`
  call outside Restack gets the deadline runner Restack uses (`gh` calls get
  60 s):
  - the push before the CI watch;
  - create_pr's push;
  - sync_base's fetch, which is already bounded.

  Pushes get 300 s and fetches 60 s. A timeout fails the stage with a note
  naming the step. Retry works.
- **A failed send.** A nudge, correction or continue whose send to the tab
  fails no longer parks as "unreachable". It is retried once on the next
  tick. If it fails again, the run parks with "couldn't type into the
  <stage> tab (<error>); open it and Retry".

## Errors and edge cases

- **A limit text with an unparseable reset:** wait 60 minutes, then try once.
- **An agent that shows a login screen mid-stage** (a token expired while it
  worked): the run parks as a login, the same as at the start.
- **`unattended` on a workflow whose agent has no no-prompt flag:** refused
  at start, as above.
- **Several runs limited on the same agent:** each waits for its own
  `until`. All are continued at the reset, in queue order, through the cap.
- **The owner's own interactive tabs** (not factory stages) are never read
  or changed by this.

## Testing

- **Factory crate:**
  - the `permissions` key (parse, default, validation);
  - the `Limited` state and its serde;
  - the `conflict` route and the `resolve_conflicts` stage in Request to
    Ready PR, with Request to PR unchanged.
- **App:**
  - the screen-text table, one test per known text with recorded real
    output;
  - reset-time parsing;
  - the hold on same-agent queued runs;
  - continue at `until`, and limit-again then park;
  - keep-awake on and off from run states;
  - the morning summary counts;
  - sync_base leaving a conflict stopped, and the route back after
    `resolve_conflicts` (temp repos);
  - push deadlines;
  - a failed send retried, then parked.
- **Live (the "done when"):** a queue of requests runs through a night on
  the sandbox in the scratch app, with:
  - one `unattended` workflow;
  - a forced app restart;
  - at least one usage limit, real or simulated by a fake agent screen in a
    test build;
  - one conflict resolved by `resolve_conflicts`.

  The morning summary matches what happened.

## Left to the builder

- Where the screen-text table lives, and how the screen text is read for
  each tab backend.
- The exact unattended flags of each agent kind, after checking each CLI's
  help.
- The Rust shape of `Limited`, and how the hold joins `queue_next`.
- The wording of the `resolve_conflicts` prompt, within the rules above.
