# `oo`: a command agents use to work together — design

Approved direction 2026-12-04. User's words: "Let the CLI do the most
meaningful step for agents-to-agents collaboration without exposing too much
security issues." They picked **B** (same task, plus helper agents) and
**helpers can edit**.

## Intent

Agents in openOrchestra can only collaborate inside a multi-repo task, one
way (fire-and-forget `delegate.sh`), through scripts that hold the task's
broker key in plain text. A single-repo task — the common case — has no
collaboration at all, and no agent can bring in another. The most useful
collaboration is a second agent on the same work: "Codex, review my diff",
"Claude, write the tests while I finish the parser". `oo` gives every agent
in a task that ability, inside a fence the user controls.

## Goals

- An `oo` command on the PATH of every agent the app launches in a task
  (single- or multi-repo), on macOS, Linux and Windows.
- `oo agents` — the agents the caller may reach: its task's member agents
  and helpers, each with a name, agent kind, repo, and busy/idle.
- `oo ask <agent> "<message>"` — delivers the message into that agent's
  terminal. The answer is **always typed into the asker's terminal** when it
  arrives (as today's A2A replies are). `ask` also waits up to 90 s and
  prints the answer if it comes that fast; otherwise it prints the request
  id and "the reply will be typed into your terminal". `oo wait <id>`
  waits again (same 90 s bound). Why (my call, from the builder check):
  agent CLIs kill a shell command after 2–10 minutes, so a long blocking
  wait would lose the answer, and two agents asking each other would
  deadlock.
- An `<agent>` is an agent tab. Names: a repo's agent is addressed by the
  repo name (it routes to that member's active agent tab, else its most
  recent live one); helpers by their label. If a repo has no agent running,
  the message is queued and delivered when an agent opens there (today's
  behaviour); the asker is told it's queued, and the task row shows it.
- `oo reply <id> "<text>"` — how an agent answers an ask or a spawn. The
  delivered message tells the receiving agent exactly this command.
- `oo spawn <agent-kind> "<message>"` — asks the user to let a new agent
  join, then opens it as a **tab in the app** and waits for its reply like
  `ask`. The caller chooses where (user's requirement, 2026-12-04):
  - `--task <name>`: any active task by name or slug (default: the caller's
    own task). Archived tasks can't be targeted.
  - `--repo <repo>`: which member folder of that task (default: the caller's
    folder in its own task, else the target task's home repo).
  - `--label <text>`: the tab's name (default "<kind> helper").
  The new tab opens in that task member's tab bar like any agent tab, marked
  as a helper of the caller; the app doesn't switch the user's view to it,
  and the task row shows it's running. Agent kind is one of the user's
  enabled agents; no extra command-line flags pass through.
- `oo tasks` — the active tasks a spawn can target: name, slug, repos.
- `--json` on every command for machine-readable output; exit codes that
  distinguish refused, timed out, and failed.
- The old `delegate.sh`/`complete.sh` scripts and their plain-text key go
  away; multi-repo delegation uses `oo ask`.

## Non-goals (this version)

- Messaging agents in other tasks, except the helper the caller itself
  spawned there (its reply comes back). Creating tasks, worktrees or branches.
- An MCP server (later: `oo mcp`, the same actions over MCP, opt-in per agent).
- Use from the user's own terminal, scripts or CI (no identity outside an
  agent launch; `oo` without one says so).
- Factory runs: their stage agents don't get `oo`.
- (Plain worktrees that aren't tasks were a non-goal here; a project's plain
  worktrees were added later, 2026-12-04, at the user's decision, as their
  own one-member scope `worktree:<registry id>`.)

## Anti-goals

- A key readable by other users, or one that outlives its tab.
- Anything reachable from another machine.
- Agents starting agents without the user knowing: every helper is a
  visible, labelled tab, and starting one needs the user's yes.
- Runaway chains: helpers can't spawn; a cap on helpers per task.
- Helpers launched with more permission than the user's own agents have.
- A caller hanging forever.

## Security model

- **Transport:** the existing per-task broker (localhost only), extended.
  Started for every task with a running agent, not only multi-repo ones.
- **Identity:** at each agent launch the app mints a random token bound to
  (task, member, agent tab) and passes it in the launch environment
  (`HARNESS_OO_URL`, `HARNESS_OO_TOKEN`). Tokens are kept in a file only the
  user can read (mode 0600, under the app's data folder, like `~/.ssh`), so
  agents that keep running across an app restart or update keep working,
  and pending asks, approval cards, helper labels and the helper count
  survive (user's decision, 2026-12-04). A token is revoked when its tab
  closes or the task is archived or deleted. A token
  can only see and act within its own task, plus: list task names
  (`oo tasks`), request a spawn into another task, and receive the reply of
  a helper it spawned there. The current per-task key file
  (`credentials.json`) and the scripts that embed it are retired.
- **Spawn approval:** a card on the target task's row, like the PR card,
  naming who asks (agent and task), which agent kind, where, and the message: **Allow once**, **Always allow for
  this task** (remembered for the task's lifetime; covers spawns into the
  caller's own task only), **Deny**. A spawn into a different task always
  asks. A native
  notification names it. Until answered, the caller waits (its ask timeout
  applies; on timeout it's told the user didn't answer).
- **Limits:** helpers can't spawn; at most 3 helpers alive per target task
  (counted where they run); a
  helper launches with the user's configured command for that agent, never
  the factory's unattended/skip-permission flags.
- **Audit:** every agents/ask/reply/spawn/approval is appended to the task's
  existing `audit.jsonl`; the task gets an "Agent activity" view listing
  them (who → whom, message preview, outcome).
- **Message text is untrusted:** delivered messages are framed as coming
  from another agent in the same task, as the PR watcher frames reviewer
  comments.

## Helpers can edit (user's decision)

A helper works in its target folder (by default the caller's) with normal permissions and can edit
files. To limit collisions (my calls): the spawn's opening prompt tells the
helper that another agent is working in the same folder and to change only
what it was asked to; the caller is told the same when its helper starts;
the helper tab shows whose helper it is. Helpers stay open after replying
until the user closes them (or the task is archived); closing one frees a
slot.

## Delivery and replies (my calls)

- Delivery reuses the factory's type-into-agent path and liveness gate:
  tmux on macOS/Linux, `oo-session` on Windows. On a Mac or Linux machine
  without tmux, `oo` says agent collaboration needs tmux (my call). Delivering to an
  agent mid-turn is allowed, as the factory does.
- The reply is explicit (`oo reply`), not scraped from the terminal. If the
  receiving agent goes idle (status Idle) without replying, the asker gets
  "went idle without replying" typed into its terminal after a grace
  period; an unanswered ask expires after 30 min (`--timeout` to change).
- An agent can't `ask` itself; asking a closed or dead agent fails at once.

## The existing A2A layer (my call)

`oo` replaces the agent-facing scripts (`delegate.sh`, `complete.sh`,
`status.sh`, `reject.sh`), `mcp-tools.json`, and the per-task key file. The
broker's internals (its A2A task store, JSON-RPC endpoints, the sidebar's
connector lines) stay, but every endpoint authenticates with a per-agent
token, and agent cards stop publishing a key. The 2026-08-09 spec's goals
otherwise stand.

## Approaches

- **Chosen — a small `oo` binary over the per-task broker**, identity from
  the launch environment. Works for every agent with no per-agent config,
  reuses the broker, the audit log and the type-into-agent path.
- Rejected — MCP server first: each agent keeps MCP config in its own file
  and format, so the app would have to install and maintain an entry per
  agent; humans and scripts can't use it. Kept as a later front end.
- Rejected — extending the Remote server: built for paired devices on the
  LAN, a broader surface than a localhost per-task broker.
- Rejected — read-only helpers (user chose editing helpers).

## Shipping

`oo` ships inside the app (next to the binary in the .app on macOS, beside
the exe on Windows, in the Linux bundle) and the agent launch prepends its
folder to PATH. CHANGELOG, README and the site describe it; the agent
context file (`agent-context.md`) documents `oo` instead of the scripts.

## Left to the builder

Crate layout (new `oo` crate vs a bin in an existing one), wire format and
endpoint names, token format, the exact card and activity-view layout
(match the PR card and sidebar), notification wording, the idle grace
period, and test layout.
