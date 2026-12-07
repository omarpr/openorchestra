# Task environments

Status: proposed on 2026-12-05. Milestones 1 (#41), 2 (the sbx spike, #40), 3 (#55) and 4 (#53) are built. This is the umbrella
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

Facts about Fly below come from its documentation as read on 2026-12-05.
Facts about `sbx` were first read from its documentation, then tested by the
milestone 2 spike on 2026-12-05 with `sbx` v0.55.0 on the development Mac.
See [`sbx` spike results](#sbx-spike-results-milestone-2). Where the two
disagree, the spike wins.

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
- **The pitch says the app is local-only by design** (`docs/pitch.md`).
  This feature sends a copy of a project's code to another machine. The
  owner decided on 2026-12-05 that this fits as an opt-in exception, and
  the pitch now says so: "Your code stays on your Mac. No openOrchestra
  account, no telemetry. The one exception is opt-in: if you give a project
  an environment, the start script you approved for it, or the built-in
  remote machine after you confirm each Start, sends a copy of the code to
  the machine you chose." See Open questions.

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
  `stale=0` clears it once the environment has caught up.
- `expires=`: when the backend will end the environment, in epoch seconds.
  An empty `expires=` clears it when the script no longer knows.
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
- **Private access works (tested).** `sbx --cloud setup ssh` writes an SSH
  alias so `ssh sbx_ID@sbx_cloud` connects. It is marked experimental. The
  docs do not say whether port forwarding or `rsync` work over it. The spike
  found that both do, so `sbx` gets a private `localhost` link and live
  sync. The SSH gateway was not fully reliable during the spike.
- **Published links are public.** `sbx --cloud port publish` returns a public
  HTTPS URL. The docs say: "Treat an exposed URL as a public endpoint."
- **No sync of its own.** `sbx cp` is a point-in-time copy that does not keep
  permissions or timestamps.
- **It expires.** The default lifetime is 1 hour. `--ttl` accepts up to the
  account's maximum or `none`. Extending an existing sandbox cannot pass 24
  hours from creation. `--on-timeout` is `stop`, `restart` or `delete`.
  Compute is not billed while stopped. The spike found that the deadline
  slides while a client is connected, and that this account refuses `none`.
- **Compose caveat.** Inside a cloud sandbox, Docker healthchecks can read
  the wrong filesystem, so services waiting on `service_healthy` can block.
  The spike did not hit this with the images it tried.
- **Cost and account.** It needs a Docker sign-in and a Docker Agentic
  Platform subscription. A 2 vCPU / 4 GB sandbox is listed at $0.14 an hour,
  billed by the second.
- **The CLI is before version 1** (v0.53 on the product page, v0.55.0 used
  by the spike), with breaking flag changes noted at v0.48.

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
- `fly apps create <name> --org <org>` creates the app without prompts
  (flyctl v0.5.27, from its help). Without a terminal a name and `--org` (or
  `FLY_ORG`) are required.
- A missing app: `fly status -a <name> --json` exits 1 with
  `Could not find App "<name>"`, and `fly apps destroy <name> --yes` exits 1
  with `app not found` (both checked against the real service).
- Not yet checked with a real deploy: that `--no-public-ips --flycast` leaves
  only a private address, that `fly proxy` to `<app>.flycast` wakes an
  auto-stopped Machine, that `-c` with a config outside the build folder
  builds that folder, that a 55 character app name is taken, and which
  builder flyctl's default (`--depot auto`) uses on the owner's organization.

## `sbx` spike results (milestone 2)

Run on 2026-12-05 from the development Mac with `sbx` v0.55.0, signed in
with the owner's Docker account and subscription. Every sandbox used the
`shell` agent. Cloud sandboxes were micro (1 vCPU / 2 GB) or small
(2 vCPU / 4 GB), each with a short `--ttl`. All were removed at the end, and
`sbx --cloud ls`, `sbx ls` and `sbx --cloud volume ls` were empty. The
spike used the cloud for about half an hour, so its numbers are a few
runs each, not a benchmark.

### The answers

1. **Port forwarding and `rsync` over `ssh sbx_ID@sbx_cloud`: yes, both
   work.**
   - `ssh -N -L <local>:localhost:<port>` reached a Python server inside
     the sandbox and a port published by a compose stack inside it. Four
     SSH sessions to one sandbox at once all worked.
   - The `shell` image has no `rsync`. `sudo apt-get install -y rsync`
     added it in 13 s (the `agent` user has passwordless `sudo`). After
     that, `rsync -a --delete` from the Mac's built-in `openrsync`
     (protocol 29) to `rsync` 3.5.0 worked. It kept file modes and mtimes,
     handled deletions and symlinks, and the second run sent only the
     changes. A 5 MB file plus 500 small files took 4 s the first time.
   - An incremental `rsync` took 2 to 5 s when it opened its own SSH
     connection, and 0.9 s when it shared one already-open connection
     (`ControlMaster`) that also carried the `-L` forward.
   - **The gateway was flaky.** `ssh.sandboxes-cloud.docker.com` resolves
     to three addresses. One SSH session hung 3 minutes into the spike.
     From about 12 minutes in, two of the addresses stopped answering on
     port 22 from the development Mac, and new
     connections failed after about 20 s with `dial gateway
     ssh.sandboxes-cloud.docker.com:22: ... i/o timeout`. The third
     address kept working, so retries got through. Connect time went from
     1 s to about 8 s in the same period. `sbx --cloud exec` kept working
     the whole time, so it seems not to go through that gateway (not
     checked).
   - **An open forward does not notice a stopped sandbox.** After
     `sbx --cloud stop`, the service answered for about 15 s more. Then
     each forwarded connection was closed with no response (curl got HTTP
     code 000), but the `ssh -N -L` process stayed up for the two minutes
     it was watched, even with `ServerAliveInterval=5`. The gateway keeps
     the SSH session open.
2. **`sbx --cloud exec -i` byte stream: clean.** 4 MB holding every byte
   value plus random data went through `cat` and back with matching
   SHA-256 hashes. Upload only and download only also matched. Nothing else
   was printed on stdout. EOF on stdin ended the command, and exit status 42
   came back as 42. It is a usable second route for sync (a `tar` stream)
   but not a good tunnel: each `exec` takes about 2 s to start, which is
   too slow to open one per browser connection. An `exec` whose client is
   killed exits 1 (`stream error: cloud request cancelled`). An `exec` cut
   off by the sandbox stopping exits 125 and prints `sandbox is not running
   (state: hibernating)`.
3. **Create to a reachable service: about 12 s when the gateway behaves.**
   `create` took 4.8 to 6 s (three runs). Starting a server with one `exec`
   took 2.5 s. The first `-L` forward then answered in 5 s, for 12.3 s in
   all. In the other timed run, SSH needed three tries because of the
   gateway, and the total was 65.5 s. On another sandbox, the first forward
   took about 19 s to answer. Restarting a stopped sandbox took 11 s.
4. **A compose stack with healthchecks: it came up.** The stack had a
   busybox service whose healthcheck tests for a file it writes after 5 s,
   `postgres:16-alpine` checked with `pg_isready`, and a web service that
   waits on both with `condition: service_healthy`. `docker compose up -d
   --wait` finished in 12 s including image pulls (Docker 29.10.1, Compose
   v5.8.1). A negative check confirmed that the healthchecks really ran:
   a container checking for a missing file stayed `unhealthy` until the
   file was created inside it, then turned `healthy`. The documented
   healthcheck problem did not show up, but only these two images were
   tried.
5. **What a client sees when a sandbox expires.**
   - **While any client is connected, it does not expire.** An attached
     `exec` or an idle `ssh -N -L` with no traffic moves the deadline to
     about now plus the TTL, about once a minute. This was seen with both
     `--on-timeout stop` and `delete`: a 2-minute `delete` sandbox with an
     attached `exec` was still running 3 minutes past its first deadline.
     Polling
     `sbx --cloud ttl` or `sbx --cloud ls` does not. So a start script
     that holds the tunnel keeps its sandbox alive until it lets go, or
     until the 24-hour ceiling (`max_remaining_seconds`; not tested).
   - **With nothing connected, `--on-timeout stop`**: about 40 s after the
     deadline the sandbox went to `stopping`, and 30 s later to `stopped`.
     Leaving the flag out is not always the same: `create --help` says the
     server then stops a sandbox that can be started again and deletes one
     that cannot. Only the `shell` sandboxes here were seen, and they were
     stoppable.
     `sbx --cloud ttl --json` then shows `"stopped":true` and
     `"expires_at":""`. A stop is a hibernation: on resume, uptime, files,
     a background Python server and the running compose containers were
     all still there. `inspect` shows `Auto-resume: enabled`. **Any new
     SSH connection or `exec` wakes the sandbox in about 6 s** and starts
     a new TTL. While it is still stopping, SSH says `channel 0: open
     failed: administratively prohibited: sandbox is hibernating; reconnect
     shortly`.
   - **With nothing connected, `--on-timeout delete`**: the sandbox left
     `sbx --cloud ls` within about 10 s of its deadline. After that,
     `ttl` and `inspect` say `sandbox '<id>' not found` (exit 1), `exec`
     says the same (exit 125), and SSH says `runtime not found` (exit
     255).
   - **A client connected through a stop** (tested with
     `sbx --cloud stop`, which `--on-timeout stop` does too) sees what
     answer 1 describes: the forward keeps listening but the service stops
     answering. An attached `exec` ends about 13 s after the stop, with
     exit 125.
6. **`--ttl none`: not available on this account.** `create` refuses with
   `--ttl none is not available: this account or its cloud server does not
   allow sandboxes with no deadline`. The account allows a TTL from 15 s to
   24 h, with either `--on-timeout stop` or `delete`.
7. **What a working session costs: about $1 for a day of one task, at list
   price.** Docker lists micro at $0.07 an hour, small (2 vCPU / 4 GB) at
   $0.14, medium at $0.28, large at $0.56 and xl at $1.12, billed by the
   second while running. An 8-hour day on a small sandbox is $1.12, so two
   tasks with an environment each all day is about $2.24, or about $45 for
   a month of 20 working days. A sandbox left behind by a crash costs at
   most its idle TTL more if it deletes on timeout, counted from when the
   last connection to it closes. A connection that outlives its script,
   such as a background SSH master, keeps the sandbox alive and billed. These are list prices,
   not a measured bill: the CLI has no usage command, and the account's
   billing page was not read. The whole spike, about 50 sandbox-minutes,
   comes to roughly $0.10 at these prices.
8. **`sbx` beside OrbStack: no trouble seen.** `sbx diagnose` passed with
   OrbStack running. A local sandbox (`--memory 2g --cpus 2`) was created
   in 19 s. Its workspace was mounted live at the same path, so an edit on
   the Mac showed up at once. Its port was published on `127.0.0.1`, and
   Docker worked inside it. The Docker context stayed `orbstack`, no
   context was added, and OrbStack's own 13 containers were running before
   and after. `sbx` uses its own VM, not OrbStack's engine.

### Other findings for milestone 3

- **`sbx --cloud setup ssh` edits `~/.ssh/config`.** It adds
  `Include ~/.ssh/sandboxes/config` at the top. That file holds a `Match`
  block whose `ProxyCommand` is `sbx --cloud ssh-connect '%r' %h %p`, which
  mints a short-lived certificate per sandbox under
  `~/.ssh/sandboxes/<id>/`. The same block in a script's own file, used
  with `ssh -F`, also worked, so a script does not need to touch the
  user's SSH config. That test ran after `setup ssh` had written
  `~/.ssh/sandboxes/known_hosts`. How a script gets the gateway's host key
  without running `setup ssh` first was not checked.
- **`ControlMaster` needs care.** The form that worked was a short
  `ControlPath` under `/tmp` with the master run in the background without
  `ssh -f`. Earlier tries with a long path and `-f` failed, and which of
  the two caused it was not isolated.
- **Use sandbox IDs, not names.** Right after a `create`, resolving a name
  sometimes failed with the subscription error (`Cloud sandboxes require a
  Docker Agentic Platform subscription`), although the account has one.
  Every `create` also warned that it could not fetch cloud secrets, with
  the same message. Commands given an `sbx_...` ID did not hit this.
- **`sbx --cloud rm` needs `--force` in a script.** With `--no-input` and
  without `--force` it refuses, because removal asks for confirmation.
  Its help says `--force` also removes a sandbox with an open SSH
  connection; that was not tried. It took about 1 s per sandbox. One
  `rm --force` sent while a sandbox was still `stopping` failed (exit 1,
  message not captured). The same command worked a minute later. Its help
  also says `rm` waits up to 60 s for the deletion and exits 0 if it is
  still in progress after that, so exit 0 does not prove the sandbox is
  gone.
- **The `shell` image** is Debian 13 (Docker Hardened Images) on arm64,
  with Python 3, git, curl, Docker and a 20 GB disk. `create --help` lists
  `--platform linux/amd64`, which was not tried.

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
   - Does `sbx` run alongside OrbStack without trouble?
   *Done when* the answers are written into this plan and the shape of
   milestone 3 is chosen. Milestone 1 does not wait for it.
   **Done on 2026-12-05.** The answers are in
   [`sbx` spike results](#sbx-spike-results-milestone-2), and the shape is
   the recommendation under milestone 3.
3. **`sbx` scripts.** A ready-made start and stop pair for `sbx --cloud`,
   with a switch for local `sbx`. Before the spike this said: if SSH
   forwarding and `rsync` work, sync live with a private link; if not, copy
   a snapshot with `sbx cp` and rely on Redeploy. The spike found that both
   work.

   **Recommended shape: live sync with a private link (my call, from the
   spike; the owner may overrule it).** In outline:

   - **Create** with `sbx --no-input --cloud create --name
     $HARNESS_ENV_NAME --on-timeout delete --ttl 30m shell` (size from the
     project), and report its `sbx_...` ID as `id=` at once. Use the ID,
     not the name, from then on.
   - **The TTL works as an idle timeout.** The start script's open SSH
     connection keeps moving the deadline, so the sandbox lives while the
     script runs. The idle 30 minutes start when the last connection to
     the sandbox closes, not when the script dies. In the spike the SSH
     master ran in the background, and a master that survives its script
     keeps the sandbox alive and billed. So the script must tie the
     master's life to its own: for example a trap that runs
     `ssh -O exit` on exit, and a master that also ends when the script's
     pipe to it closes, which covers `kill -9`. With that, if the script
     dies or the Mac crashes, the sandbox should delete itself about 30
     minutes later (a sleeping Mac was not tried). That bounds the
     "paid environment nobody knows is running" anti-goal. Check it by
     killing only the script (`kill -9`) while the tunnel is idle and
     polling `sbx --cloud ttl --json <id>` until it says `not found`, the
     same signal Stop waits for, within the TTL plus a couple of minutes,
     counted from the kill. Polling does not move the deadline. The
     deadline in force at the kill is at most the TTL away, so the margin
     covers the deletion landing about 10 s after it and the SSH master
     taking a moment to end. Use `delete`, not `stop`: a stopped sandbox
     wakes on any SSH or `exec`, so a retry loop would quietly resume it
     and its billing. The docs say a sandbox cannot pass 24 hours from
     creation (not tested). If so, the
     environment then ends, and Start makes a new one.
   - **One SSH connection** through the script's own `ssh -F` file (not
     `sbx --cloud setup ssh`, which edits `~/.ssh/config`), as a
     `ControlMaster`. It carries `-L $HARNESS_ENV_PORT:localhost:<port>`
     and every `rsync`. The link is `localhost`, so it is private, and the
     Ports tab's Tailscale share applies as planned.
   - **Live sync** by running `rsync -a --delete` over that connection when
     the worktree changes, about 1 s per change. Install `rsync` in the
     sandbox at start (13 s), or use a template that has it. If a change
     has not synced within a few seconds (the sync failed, is hanging on
     the gateway, which took about 20 s to time out in the spike, or is
     waiting for a reconnect), report `stale=1` and keep retrying. Report
     `stale=0` only after a sync that started after the latest change has
     succeeded. Waiting a few seconds, instead of marking every edit,
     keeps the marker from flashing on each save, since a sync normally
     takes about 1 s.
   - **Retry and watch.** Reconnect SSH with backoff, because the gateway
     dropped connections during the spike. Before each reconnect, read
     `sbx --cloud ttl --json <id>`, and reconnect only if it says neither
     `not found` nor `"stopped":true`. Those two go to the handling below,
     because a reconnect to a stopped sandbox would wake it. An open
     forward does not notice that the sandbox has stopped or gone, so the
     script also polls the same command while connected. `not found`
     means the sandbox is
     gone: report `gone=1` and exit, which shows Ended. `"stopped":true`
     means something else stopped it (in the spike, a `delete` TTL
     deleted and did not stop).
     The sandbox still exists, so do not report `gone=1`, and do not
     reconnect, because a new connection wakes it. Report a `note=`, end
     the SSH master and exit non-zero, so the environment shows Left
     running with its ID and Stop deletes it. What `expires=` should say
     depends on the SSH master. While it is connected, `expires_at` moves
     forward about once a minute and is not when the sandbox will end, so
     report the 24-hour ceiling, now plus `max_remaining_seconds` from the
     same `ttl --json` (the ceiling was not tested). While it is down and
     the script is retrying, `expires_at` stops moving and is the real
     end, so report that, and switch back to the ceiling on reconnect.
     If `ttl --json` cannot be read while the master is down, report an
     empty `expires=` so the task does not keep showing the ceiling.
   - **Stop** runs `sbx --no-input --cloud rm --force <id>`, retrying for a
     minute or two, and treats `not found` as success too. A 0 exit from
     `rm` is not enough: it can exit 0 while the deletion is still going
     on. So Stop then polls `sbx --cloud ttl --json <id>` (or `inspect`)
     until it says `not found`, and only then reports `gone=1`. If the ID
     is still there, or its state cannot be read, when the retries run
     out, Stop exits non-zero without `gone=1`, so the environment shows
     Left running and keeps its ID for another Stop.
   - **Fallback, not in the first version:** if the SSH gateway stays
     unreachable, `sbx --cloud exec -i` can still carry a `tar` stream for
     sync, but there is no private link without SSH.

   Snapshot with Redeploy, and a public link behind a per-environment
   action, are not needed for `sbx`. Fly (milestone 4) stays a snapshot
   backend.

   *Done when* a real project of the owner's runs for two tasks at once on
   `sbx` cloud with no containers on the laptop, each link opens privately,
   an expired sandbox shows as Ended, and archiving both tasks leaves
   `sbx --cloud ls` empty. A sandbox with its script attached does not
   expire, so the Ended check removes the sandbox from outside with
   `sbx --no-input --cloud rm --force <id>` (`--force` because the script's
   SSH connection is open), which the script's poll then reports.
4. **Fly scripts** (optional; the owner decides whether it is wanted). The
   same as milestone 3 for Fly, as a snapshot backend.
   Built as `docs/specs/task-environments-m4-fly-scripts.md`: a **Ready-made**
   menu in the scripts editor writes the pair. Start deploys a snapshot to a
   private app (`--no-public-ips --flycast`, auto-stop), forwards the port
   with `fly proxy` to `<app>.flycast` and marks itself stale when the
   worktree's code changes. Stop destroys only an app of its own naming.
   *Done when* the same two-task check passes on Fly and `fly apps list`
   shows nothing left after archiving.
5. **Built-in remote Docker machine.** A machine registered in Settings. The
   app owns sync, the compose stack per task and the tunnel, on top of the
   same record, states and actions as milestone 1. No script is needed.
   Built as `docs/specs/task-environments-m5-remote-machine.md` (OO-5): a
   machine in **Settings > Environments**, an app-shipped start and stop
   pair run through milestone 1's Start path, a consent dialog on every
   Start, and a new **Disconnected** state. The real-machine check is still
   pending.
   *Done when* a project with a compose file gets an environment on a
   registered machine from Start alone, after the consent dialog. **Cable
   test:** with the environment Running, cutting the Mac's network shows it
   Disconnected within about 20 s, and restoring it shows Running again with
   the same link and the stack not restarted. With the stack removed on the
   machine meanwhile, it comes back Ended and Start brings up a new stack;
   with the stack only stopped, it comes back Left running and Start
   recovers it in place.

### Later, not scheduled

- **Agents inside the environment.** The owner chose project only. Running
  the agent in a sandbox or in the cloud needs the launch changes found in
  the first assessment: the launch seam in `AgentLaunchPrep::resolve`, status
  hooks, `oo`, transcripts and port detection.
- **Windows.** After checking how hook scripts run there.
- **Environments for factory runs,** so the verification stage can test
  against a running copy.

## Open questions

- **Local-only by design. Decided on 2026-12-05 (OO-6).** Sending code off
  the Mac fits the pitch as an opt-in exception. The workspace and the agent
  stay on the Mac. A copy of the code leaves only through a start script the
  user approved for that project, or (milestone 5) through the built-in
  remote machine after the user confirms that Start. Ready-made scripts
  still ship (milestone 3's `sbx` pair, the optional Fly pair). The pitch
  keeps "local-only by design" and adds that remote environments are
  opt-in, per project, by script or by confirming each Start of the
  built-in remote machine. Its promise now reads as quoted under
  Constraints.
- ~~**Which built-in backend.**~~ Answered on 2026-12-06: a remote Docker
  machine the user registers in Settings and reaches over SSH, not a
  built-in `sbx` (OO-5).
- **The unconfirmed design.** Start on demand, the foreground rule, Redeploy,
  one environment per member repo and the Ports tab placement are proposals.
- ~~**Whether SSH into a cloud sandbox carries forwarding and `rsync`.**~~
  Answered by milestone 2: it does.
- **How reliable the `sbx` SSH gateway is.** Two of its three addresses
  stopped answering during the spike. Half an hour is not enough to say
  whether that is normal. Milestone 3 retries, and the owner's real use
  will tell.
- **The live-sync shape for milestone 3** is the spike author's
  recommendation. The owner may still choose snapshot with Redeploy.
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
