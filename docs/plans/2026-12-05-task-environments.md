# Task environments

Status: proposed on 2026-12-05. Nothing implemented yet. This is the umbrella
plan; each milestone below gets its own design in `docs/superpowers/specs/`
before it is built.

Lines marked **(my call)** were decided by the author of this plan, not by the
project owner. They are proposals until confirmed. The owner decided three
things: the environment runs the project and not the agent; it is for the
developer on the Mac and people they authorize; and the order is a generic
contract first, then a built-in remote Docker machine. The owner also named
Docker Sandboxes (`sbx`) as the backend they prefer. That the environment
runs off the Mac is the author's reading of the owner's words (see Intent),
shown to the owner and not corrected.

Facts about `sbx` and Fly below come from their documentation as read on
2026-12-05. Nothing was run: `sbx` is not installed on the development Mac.

## Intent

A task gets an **environment**: a running copy of the project for that task's
worktree, with a link you can open, that goes away with the task. Several
tasks can each have one at the same time without filling the laptop with
containers, because the environment runs somewhere else. Where it runs is
pluggable, so no one vendor is the foundation.

The reading behind "runs somewhere else": the owner wrote "Don't have many
docker machines or processes running locally". This plan takes that as the
reason for the feature **(my reading)**.

## Goals

- **One environment per task and project.** Defined once per project, the
  same for every task of that project.
- **Runs off the Mac.** The first backends are remote. A local backend stays
  possible but is not the point.
- **Private by default.** The link is `localhost` on the developer's Mac.
  Other people get in only through a share the developer switches on.
- **Any backend.** A backend is a pair of scripts. The app knows nothing
  about `sbx`, Fly or SSH until a built-in backend is added.
- **Visible.** Starting an environment is a tab you can read. Its state and
  link show on the task.
- **Gone with the task.** Archiving or removing a task stops its environment.

## Non-goals

- Running the agent inside the environment. The agent stays on the Mac, as
  today. Sandboxed or cloud agents are a separate project (see Later).
- A deploy platform. No builds, no registries, no secrets store of our own.
- Production or long-lived staging. An environment lives as long as its task
  at most.
- Public links as a feature. A backend whose only link is public is not
  shipped as a ready-made script without the owner's explicit decision
  **(my call)**.
- Projects that only build on macOS. Remote backends are Linux.

## Anti-goals

- **A paid environment nobody knows is running.** If a task is gone and its
  remote environment is still up, the feature has failed.
- **A link that becomes public without a per-environment action by the
  user.** Same rule as the Ports tab's public share.
- **Code leaving the machine by surprise.** A project's code is sent
  somewhere only by a script the user approved for that project.
- **A stale environment that looks live.** If a backend shows old code, the
  task says so.

## Constraints found in the code

- **Project scripts exist.** Setup and teardown live in
  `<data_dir>/hooks/<repo>.toml` with scripts under
  `<data_dir>/hooks/<repo>/scripts/` (`crates/worktrees/src/hooks.rs:1-14`).
  Phases are `HookScriptPhase::Setup` and `Teardown` (`hooks.rs:25-45`).
  Scripts get `HARNESS_REPO_ROOT`, `HARNESS_WORKTREE`, `HARNESS_BRANCH`,
  `HARNESS_TASK_SLUG`, `HARNESS_TASK_ID` and `HARNESS_HOME_WORKTREE`
  (`hooks.rs:73-104`).
- **Scripts need approval.** `HooksConfig::load_trusted` refuses scripts that
  were never approved or have changed since.
- **There is a second, task-level layer.** `TaskHooks` (`hooks.rs:693`) holds
  scripts for one task. Environments use the project layer **(my call)**.
- **Setup runs in a visible shell tab** by typing one line into its tmux
  session (`crates/harness-app/src/workspace/actions/tasks.rs:1022`). Without
  tmux it runs once in the background and reports in a note
  (`tasks.rs:995`). A long-running start script has no home in that
  second branch.
- **Teardown is skipped when not approved, and the task is still removed**
  (`teardown_hooks`, `crates/harness-app/src/workspace/lifecycle.rs:166-187`,
  and the same for a task's own scripts at `lifecycle.rs:198-207`). That is
  fine for
  local cleanup. For a remote environment it would leave something running
  and billed.
- **An archived task's teardown ran at archive time** (`lifecycle.rs:195`).
- **Tasks can span several repos** (`crates/worktrees/src/tasks.rs:26-43`).
  The task record has no field for an environment.
- **The Ports tab** (`crates/harness-app/src/ports.rs`,
  `docs/superpowers/specs/2026-11-18-ports-panel-design.md`) lists listening
  ports per task by walking each tmux session's process tree, and shares a
  port through Tailscale, privately or publicly.
- **A file watcher exists.** `status-watch` watches files under
  `<worktree>/.harness/`.
- **Windows has no tmux.** `oo-session` stands in for it. Hook scripts are
  `.sh`. How they run on Windows was not checked.
- **`docs/pitch.md:142-144` says the app is local-only by design**, with no
  cloud or SSH workspaces, and the pitch repeats "Everything stays on your
  Mac. No account, no cloud, no telemetry" (`pitch.md:245`, `:284`). This
  feature sends a project's code to another machine. See Open questions.

## Approaches

Three were considered. The owner picked the first, then the second.

1. **A small contract, backends as scripts.** The app adds start and stop
   scripts beside setup and teardown. A script starts the environment
   anywhere and reports a link and state back. Smallest and most generic, no
   vendor tie. Sync and privacy are only as good as the script.
2. **A built-in remote Docker machine.** The user registers a machine they
   own. The app syncs the worktree, runs the compose stack per task and
   tunnels ports back. Best experience and private by construction. The app
   then owns sync, tunnels and failure handling.
3. **Built-in `sbx --cloud` only.** No machine to own, but it ties the
   feature to one vendor, a paid subscription and a CLI before version 1.

After that choice the owner named `sbx` as the backend they prefer. It fits
approach 1 as the first ready-made script pair, so the order below is:
contract, `sbx`, optional Fly, then the built-in machine.

## Design

Everything in this section is **(my call)** unless it repeats a decision
listed at the top. The owner was shown most of it and has not yet confirmed
it.

### Scripts

A project gains two more phases beside setup and teardown: **start** and
**stop**. They are edited in the same scripts editor, stored in the same
place and approved the same way.

Besides today's `HARNESS_*` values, both scripts receive:

- `HARNESS_ENV_NAME`: a stable name for this environment, built from the
  project and task, safe to use as a remote resource name.
- `HARNESS_ENV_PORT`: a local port reserved for this environment. It is kept
  in the environment's record so it stays the same across restarts.
- `HARNESS_ENV_FILE`: the file the script reports into.
- `HARNESS_ENV_DIR`: a folder for the script's own state.

### Reporting back

The script appends `key=value` lines to `HARNESS_ENV_FILE`. The last value of
a key wins. The app watches the file.

- `url=`: the link to show. If absent, the link is
  `http://localhost:$HARNESS_ENV_PORT` once that port is listening.
- `id=`: the backend's own identifier, shown when something is left running.
- `note=`: one line of text shown beside the state.
- `stale=1`: the environment is showing older code than the worktree.
- `expires=`: when the backend will end the environment, in epoch seconds.
- `gone=1`: the script has confirmed that nothing is left on the backend.

A snapshot script cannot see edits made after it deployed, so `stale=1` alone
is weak. The alternative, for milestone 1's design to settle: the script
declares itself a snapshot backend and the app marks the environment stale
when the worktree changes after the last start. Check whether `diff_watch.rs`
or `git_watch.rs` can supply that.

### One rule for "running"

The start script runs in the foreground in its own tab on the task, called
Environment. **The environment is running while that script is running.**
That rule decides what the task shows. It does not decide whether something
is still up on the backend: see Nothing left behind.

- A live-sync backend naturally stays in the foreground: it holds the sync
  loop and the tunnel.
- A backend that starts something detached ends its script with a loop that
  checks the remote side. When the remote side is gone (for example it
  expired), the loop exits and the task shows that the environment ended.
  This is how "gone without Stop" is noticed, with no backend knowledge in
  the app.

States: Stopped, Starting (running, no link yet), Running, Stopping, Failed
(start exited with an error), Ended (start exited by itself and reported
`gone=1`) and Left running (start is not running, and nothing has confirmed
the backend side is gone).

### Actions

- **Start.** On demand from the task. A per-project switch turns on "start
  with the task".
- **Stop.** Runs the stop script, then ends the start script's tab.
- **Redeploy.** Ends the start script and runs it again without running
  stop. Start scripts must therefore be safe to run on an environment that
  already exists. This is what refreshes a backend that only shows a
  snapshot of the code.

### Nothing left behind

The start script running on the Mac says nothing certain about the backend.
A reboot, a dead tmux server or a start that fails after it created the
remote resource all end the script while something may still be up and
billed. So the record, not the script, is what tracks the backend:

- **The record opens at Start and closes only when a stop succeeds** or the
  script reported `gone=1`.
- When an environment starts, the app copies the approved stop script into
  the record. Stop always runs that copy, even if the project's script has
  since been edited or cleared. This closes the gap the teardown rule would
  leave.
- **If the start script is not running and the record is still open**, the
  environment is Left running. That covers a failed start, a crash, a
  reboot and a lost tmux server. The task shows it, with Stop and Start.
- **Archiving or removing a task runs the saved stop copy for every open
  record**, whatever its state. If a stop fails, the removal goes on, and
  the environment stays in a **Left running** list that shows its name,
  `id`, link and the stop output, with Retry. The list outlives the task.
- Quitting the app does not stop environments. Their tabs live in tmux, and
  the app picks them up again on launch.
- Restoring an archived task leaves its environment stopped.

### Tasks with several repos

Each member whose project has a start script gets its own environment, with
its own port and tab.

### What you see

A section at the top of the task's Ports tab, and a small mark on the task's
sidebar row:

```
Environment   ● Running   localhost:41207   expires in 5h
              [Open]  [Copy link]  [Redeploy]  [Stop]  [Show output]
```

The exact look is the owner's to decide in milestone 1's design.

### Access for other people

Nothing new. The reserved port is a local listener, so the Ports tab's
private Tailscale share applies to it. Milestone 1 checks that the Ports tab
attributes a tunnel started in the Environment tab to the right task.

### Ready-made scripts

The scripts editor offers script pairs to start from. Each one says in its
first lines what it sends where. Planned: `sbx`, then Fly.

## What the documentation says about the backends

### Docker Sandboxes cloud (`sbx --cloud`)

- **Fit.** One sandbox per environment, sized from 1 vCPU / 2 GB to
  16 vCPU / 32 GB, created and removed from the CLI without prompts.
- **Private access is possible but unconfirmed.** `sbx --cloud setup ssh`
  writes an SSH alias so `ssh sbx_ID@sbx_cloud` connects. It is marked
  experimental. The docs do not say whether port forwarding or `rsync` work
  over it. If they do, `sbx` gets a private `localhost` link and live sync.
- **Published links are public.** `sbx --cloud port publish` returns a public
  HTTPS URL. The docs say: "Treat an exposed URL as a public endpoint."
- **No sync of its own.** `sbx cp` is a point-in-time copy that does not keep
  permissions or timestamps.
- **It expires.** The default lifetime is 1 hour. `--ttl` accepts up to the
  account's maximum or `none`. Extending an existing sandbox cannot pass 24
  hours from creation. `--on-timeout` is `stop`, `restart` or `delete`.
  Compute is not billed while stopped.
- **Compose caveat.** Inside a cloud sandbox, Docker healthchecks can read
  the wrong filesystem, so services waiting on `service_healthy` can block.
- **Cost and account.** It needs a Docker sign-in and a Docker Agentic
  Platform subscription. A 2 vCPU / 4 GB sandbox is listed at $0.14 an hour.
- **The CLI is before version 1** (v0.53 on the product page), with breaking
  flag changes noted at v0.48.

### Docker Sandboxes local (`sbx`)

The same script without `--cloud` runs the environment in a VM on the Mac.
The worktree is passed through live at the same path and ports are published
to `127.0.0.1`. The documented problem with git inside a mounted worktree
does not matter here, because the environment only runs the code. It does not
take load off the laptop, so it is a variant and not the goal.

### Fly

- `fly deploy` builds from the worktree folder, so it picks up uncommitted
  edits. It shows a snapshot, so it relies on Redeploy.
- `fly deploy --no-public-ips` allocates no public address, and
  `fly proxy <local>:<remote>` forwards a local port over WireGuard.
- `fly apps destroy <name> --yes` removes it.
- The pages read do not name a non-interactive way to create the app.

## Milestones

Each one is its own design, plan and PR.

1. **The contract.** Start and stop phases in project scripts, the
   environment record, the reserved port, the report file, the states, the
   Environment tab, Start / Stop / Redeploy, stop on archive and remove, the
   Left running list, and the section in the Ports tab. No vendor account
   is needed.
   *Done when*, in a scratch app, a start script that serves a folder on
   `HARNESS_ENV_PORT` gives two tasks a working link each at the same time;
   Redeploy restarts one; quitting and reopening the app shows both still
   running; archiving a task stops its environment; a stop script that
   fails puts the environment in Left running; a start script that fails
   after reporting an `id` shows Left running and not Stopped; and after the
   tmux server is killed (standing in for a reboot) both environments show
   Left running, and Stop closes them.
   macOS and Linux only. Without tmux, Start is switched off with a note.
2. **`sbx` spike.** Throwaway, no product code. It needs the owner to
   install `sbx`, sign in to Docker and hold the cloud subscription.
   A sandbox must name an agent even when none is wanted, so the spike uses
   the `shell` agent. It answers:
   - Do port forwarding and `rsync` work over `ssh sbx_ID@sbx_cloud`?
   - If not, does `sbx --cloud exec -i` pass a clean byte stream? That would
     be a second private route for both the tunnel and the sync.
   - How long is it from create to a reachable service?
   - Does a compose stack with healthchecks come up?
   - What does a client see when a sandbox expires?
   - Is `--ttl none` available on the account?
   - What does a typical working session cost?
   *Done when* the answers are written into this plan and the shape of
   milestone 3 is chosen. Milestone 1 does not wait for it.
3. **`sbx` scripts.** A ready-made start and stop pair for `sbx --cloud`,
   with a switch for local `sbx`. If the spike confirms SSH forwarding and
   `rsync`, it syncs live and the link is private. If not, it copies a
   snapshot with `sbx cp`, relies on Redeploy, and the owner decides whether
   a public link behind an explicit per-environment action is acceptable.
   *Done when* a real project of the owner's runs for two tasks at once on
   `sbx` cloud with no containers on the laptop, each link opens privately,
   an expired sandbox shows as Ended, and archiving both tasks leaves
   `sbx --cloud ls` empty.
4. **Fly scripts** (optional; the owner decides whether it is wanted). The
   same as milestone 3 for Fly, as a snapshot backend.
   *Done when* the same two-task check passes on Fly and `fly apps list`
   shows nothing left after archiving.
5. **Built-in remote Docker machine.** A machine registered in Settings. The
   app owns sync, the compose stack per task and the tunnel, on top of the
   same record, states and actions as milestone 1. No script is needed.
   *Done when* a project with a compose file gets an environment on a
   registered machine from Start alone, and pulling the network cable shows
   the environment as Ended and recovers on Start.

### Later, not scheduled

- **Agents inside the environment.** The owner chose project only. Running
  the agent in a sandbox or in the cloud needs the launch changes found in
  the first assessment: the launch seam in `AgentLaunchPrep::resolve`, status
  hooks, `oo`, transcripts and port detection.
- **Windows.** After checking how hook scripts run there.
- **Environments for factory runs,** so the verification stage can test
  against a running copy.

## Open questions

- **Local-only by design.** `docs/pitch.md:142-144` rules out cloud and SSH
  workspaces, and the pitch promises "Everything stays on your Mac". This
  feature keeps the workspace local and sends a copy of the
  code out, by an approved script. Whether that still fits the pitch, and
  how the pitch should say it, is the owner's call.
- **Which built-in backend.** The owner chose a remote Docker machine for
  milestone 5 before naming `sbx` as the preferred backend. If milestone 3
  goes well, the built-in backend could be `sbx` instead. Decide after
  milestone 3.
- **The unconfirmed design.** Start on demand, the foreground rule, Redeploy,
  one environment per member repo and the Ports tab placement are proposals.
- **Whether SSH into a cloud sandbox carries forwarding and `rsync`.**
  Milestone 2.
- **Secrets.** A running project usually needs environment values. This plan
  leaves them to the script and the backend's own store. Whether the app
  should help is undecided.
- **What "authorized persons" means beyond a Tailscale share.** For example
  people outside the developer's tailnet.
- **A machine to test milestone 5 against.**

## Verification

- Unit tests for the report file, the state rules, port reservation and the
  stop-script copy, in the headless crates so they run on Linux and Windows
  CI.
- `cargo test` in the repo root and, separately, in `crates/harness-app`,
  which the root build skips.
- No `cargo fmt` in `crates/harness-app`.
- A visual check of each milestone in an isolated scratch app bundle, never
  the owner's running app.
- Milestones 3 to 5 are checked against the real service, not a stand-in.
