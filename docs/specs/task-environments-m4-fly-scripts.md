# Task environments M4: Fly scripts

Status: draft, 2026-12-05. Linear OO-4. Milestone 4 of
`docs/plans/2026-12-05-task-environments.md`, built on the M1 contract
(`docs/superpowers/specs/2026-12-05-task-environments-m1-design.md`, merged
in #41).

## Problem

The owner wants a ready-made start and stop script pair that runs a task's
environment on Fly.io, so a task can have a running copy of its project off
the Mac with a private link, and nothing is left on Fly when the task goes.
The ticket asks for:

- a start script that deploys the worktree folder to a Fly app named after
  the environment, with no public address, and forwards `HARNESS_ENV_PORT`
  to it;
- a stop script that destroys the app;
- a first line in each script that says what it sends where.

Fly is a snapshot backend: the environment shows the code as of the last
deploy, and Redeploy picks up new edits.

M1 ships no ready-made scripts, and nothing in the scripts editor offers a
pair to start from. Milestone 3 (`sbx`, OO-3) has not started, so this
milestone also builds that small mechanism, shaped so the `sbx` pair can be
added later as data.

## What flyctl does (checked in this stage)

Seen with flyctl v0.5.27 on the development Mac, from `--help` and from
read-only commands. Nothing was deployed.

- `fly apps create <name> --org <org>` creates an app without prompts. Without
  a terminal a name and `--org` (or `FLY_ORG`) are required. It writes no
  `fly.toml` unless `--save`. This answers the plan's "not confirmed" point.
- `fly deploy [WORKING_DIRECTORY]` builds that folder. It takes `-a`, `-c`,
  `--dockerfile`, `--ignorefile`, `--no-public-ips`, `--flycast` (allocate a
  private IPv6 address), `--ha` (default true: spare Machines), `--yes`,
  `--vm-size`, `--vm-memory`. Remote builds are the default.
  `--depot` defaults to `auto`, so which builder runs is not fixed: Depot
  (a separate build company Fly works with) or a Fly remote builder app in
  the organization. The owner's account lists no `fly-builder-*` app, which
  suggests Depot did its past builds (not checked).
- `fly proxy <local:remote> [host] -a <app>` forwards over WireGuard, binds
  `127.0.0.1` by default, starts the local Fly agent if needed, and has
  `--watch-stdin` (exit when stdin closes). The default host is
  `<app>.internal`.
- A missing app: `fly status -a <name> --json` exits 1 with
  `Could not find App "<name>"`; `fly apps destroy <name> --yes` exits 1 with
  `app not found`.
- The owner's account already has 13 apps of its own, so "nothing in
  `fly apps list`" can only mean none of the environment apps (Decisions).
- M1 runs each start copy and the stop copy by path (`run.sh` calls the
  start copy directly; stop goes through the login shell with the copy's
  path), so the shebang decides the interpreter. `#!/usr/bin/env bash` may
  find macOS's `/bin/bash` 3.2.

Not checked, needs a real deploy (the implementer confirms each, see
Validation): `--no-public-ips` together with `--flycast` and an
`[http_service]` leaves only a private address; `fly proxy` to
`<app>.flycast` reaches the service and wakes a stopped Machine; `-c` with a
config file outside the build folder builds the given folder; the maximum
length of a Fly app name; what `fly apps create` prints when a name is taken
by another account; which builder flyctl's default uses on the owner's
organization.

## Behavior

### Getting the scripts

- In the scripts editor, when the Start or Stop phase is open, the bar shows
  a **Ready-made** chip before **Clear**. It opens a small menu with one
  entry per ready-made pair. M4 has one: **Fly**, with the hint "Deploys a
  snapshot to Fly.io; Redeploy updates it".
- Choosing a pair writes its start script to the project's `start.sh` and its
  stop script to `stop.sh`, sets the project's start and stop phases to those
  two files only (setup and teardown are untouched), and opens `start.sh` in
  the editor.
- If the project's start or stop phase holds anything other than the blank
  template (or nothing), a confirm comes first: title "Replace {repo}'s start
  and stop scripts?", body "The Fly scripts take their place. Unsaved edits in
  the editor are lost.", buttons **Cancel** and **Replace**.
- The scripts are ordinary project scripts after that: the user edits the
  variables at the top, and the next Start asks for approval as for any
  changed script (the fingerprint covers all four phases).
- Environments already running are not affected: Stop runs the copy taken at
  their Start.

### The Fly start script

Line 1 is the shebang. Line 2, the first line a reader sees:

```
# Sends this worktree folder (uncommitted edits and untracked files included, minus what .dockerignore leaves out) to Fly.io's builder (Depot, a build company Fly uses, or a builder app in your Fly organization, whichever flyctl picks) and runs it as a private app in your Fly organization.
```

Then a short header: what the script needs (`fly` installed and signed in,
a `Dockerfile` in the worktree), that the link is private
(`localhost`, through `fly proxy`), that it shows a snapshot and Redeploy
updates it, that a compose stack or a database is not set up for you, and
that secrets go in Fly's own store (`fly secrets set -a <app>`, the app name
is the `id` the Environment tab shows).

Variables at the top, each overridable from the environment:

| Variable | Default | Meaning |
| --- | --- | --- |
| `FLY_ORG` | `personal` | Fly organization the app is created in. |
| `FLY_REGION` | empty (flyctl picks) | `primary_region` of the app. |
| `INTERNAL_PORT` | `8080` | Port the app listens on inside the Machine. |
| `DOCKERFILE` | `Dockerfile` | Path relative to the worktree. |
| `VM_SIZE` | `shared-cpu-1x` | Machine size. |
| `VM_MEMORY` | `1024` | Machine memory in MB. |
| `AUTO_STOP` | `stop` | `stop`, `suspend` or `off`: what Fly does with an idle Machine. |

Both scripts are bash and must run under macOS's `/bin/bash` 3.2: no
`coproc`, no `{var}>` file descriptors, no associative arrays. Process
substitution (`exec 3> >(…)`) is fine.

What it does, in order:

1. **Checks** before creating anything, each failing with a `note=` and exit
   1 (state Failed, no `id`): `fly` is on `PATH` ("fly is not installed"),
   `fly auth whoami` works ("not signed in to Fly: run fly auth login"), the
   Dockerfile exists ("no Dockerfile in the worktree"). A worktree without
   `.dockerignore` is not refused; the note says "no .dockerignore: the whole
   folder is sent".
2. **App name.** Read from `$HARNESS_ENV_DIR/app-name`. If absent, make
   `$HARNESS_ENV_NAME-<6 random hex>` (lowercase), trimmed from the end of the
   environment name if longer than Fly allows, and save it there before
   creating anything. The suffix keeps two Fly accounts from fighting over
   one name. The reported `id` is never used as the name: an `id` left by an
   earlier, different start script must not steer a deploy or a destroy.
3. **Create if missing.** `fly status -a $APP --json`: exit 0 means it exists
   (Redeploy, or a Start after Left running), so skip. A `Could not find App`
   message means create it with `fly apps create $APP --org $FLY_ORG`. Any
   other failure: note "cannot reach Fly: <first line>" and exit 1. A create
   that fails: note with flyctl's first error line, forget the saved name (so
   the next Start draws a new suffix) and exit 1. Fly's filter refuses some
   words in a name, for example "verify". Once the app
   exists, by either branch, append `id=$APP`.
4. **Config.** Write `$HARNESS_ENV_DIR/fly.toml`: `app`, `primary_region` when set,
   `[http_service]` with `internal_port`,
   `force_https = false`, `auto_stop_machines = $AUTO_STOP`,
   `auto_start_machines = true`, `min_machines_running = 0`, and `[[vm]]` with
   size and memory. The worktree is not touched. No `[build] dockerfile`:
   flyctl v0.5.27 joins it to the config's folder even when it is absolute
   and then ignores `--dockerfile`, so every deploy failed with "dockerfile
   ... not found" (seen on real Fly). The Dockerfile goes in `--dockerfile`
   only.
5. **Fingerprint** the worktree (see Staleness), then **deploy**:
   `fly deploy "$HARNESS_WORKTREE" -c <config> -a $APP --dockerfile <path>
   --no-public-ips --flycast --ha=false --yes` (flyctl's default builder), with `--ignorefile` pointing at
   the worktree's `.dockerignore` when there is one. A failed deploy: note
   "deploy failed (see output)" and exit 1, which shows Left running because
   an `id` was reported. Stop destroys it.
6. **Proxy.** Start `fly proxy $HARNESS_ENV_PORT:80 $APP.flycast -a $APP
   --quiet --watch-stdin` with its stdin a pipe the script holds open, so it
   ends when the script ends for any reason, `kill -9` included. A `trap` on
   EXIT, HUP, INT and TERM also kills it. The link is the M1 default,
   `http://localhost:$HARNESS_ENV_PORT`, once the port answers: the script
   waits up to `LINK_WAIT_SECS` (60) for an HTTP answer through the proxy
   before the note, since on real Fly the first request right after a deploy
   came back empty. Note:
   "Fly app $APP, deployed HH:MM".
7. **Foreground loop**, until the script is ended:
   - every 5 s, the staleness check;
   - if the proxy has exited, start it again (backoff 2, 4, 8 … up to 30 s),
     note "reconnecting to Fly";
   - every 30 s, `fly status -a $APP --json`. Exit 0: nothing to do. A
     `Could not find App` message: delete `app-name`, append `gone=1`, note
     "the Fly app is gone", exit 0 (state Ended). Any other failure: note "cannot reach Fly",
     keep going. Only that exact not-found message counts as gone, so a
     network failure never closes the record while the app still bills.

The script never writes `expires=`: a Fly app has no deadline.

### Staleness

The start script marks itself stale; the app does not detect it.

- The fingerprint is a `git hash-object --stdin` of: `git rev-parse HEAD`,
  `git diff HEAD --binary`, and for each untracked, not ignored file
  (`git ls-files -o --exclude-standard -z`) its path and `git hash-object`.
  Every git call excludes `.harness/` (pathspec `:(exclude).harness`), where
  agents and the app write while a task runs, so the marker does not flap.
  Read-only: it writes nothing to the repo. Portable to Linux (no `shasum`).
- Taken just before `fly deploy`. After a successful deploy, the script
  writes `stale=0` if the fingerprint is unchanged, otherwise `stale=1`.
- Every 5 s in the loop, a fingerprint different from the deployed one
  writes `stale=1` once (only on the change, not each tick). Redeploy clears
  it, as M1 already does by dropping every key but `id`.
- Edits to files git ignores (for example `.env`) do not mark it stale.
  Accepted.

### The Fly stop script

Line 2:

```
# Sends nothing from your code: it asks Fly.io to destroy this environment's app.
```

1. The app name is `$HARNESS_ENV_DIR/app-name`, else the last `id=` in
   `$HARNESS_ENV_FILE`. Either way it is used only if it is
   `$HARNESS_ENV_NAME-` (or the trimmed form) followed by 6 hex characters,
   the shape the start script makes. Anything else is never destroyed: with
   no such name, exit 0 (this pair created nothing). This keeps Stop from
   destroying an app the account holds for other reasons.
2. `fly` missing or not signed in: print why and exit 1 (Left running, so
   the record stays open).
3. `fly apps destroy $APP --yes`, up to 3 tries 10 s apart. Exit 0 or an
   `app not found` message count as done. No try or check starts past
   `STOP_BUDGET_SECS` (100), so the whole stop stays under M1's 120 s.
4. Confirm: poll `fly status -a $APP --json` every 5 s for up to 30 s until
   it prints `Could not find App`. Then append `gone=1`, delete
   `$HARNESS_ENV_DIR/app-name` (so the next Start makes a fresh name rather
   than reusing one Fly may still hold) and exit 0.
5. Otherwise print the last error and exit 1, with no `gone=1`: the
   environment stays Left running with its `id`, and Retry or Stop tries
   again.

The whole stop stays under M1's 120 s stop timeout.

### Edge cases

- **Redeploy** runs start again: the app exists, so no create; the old
  proxy died with the old tab, so the port is free; a new deploy and proxy.
- **Start after Left running or a reboot** reuses `app-name`, so it never
  makes a second app.
- **Stop, then Start** in the same task: Stop deleted `app-name`, so Start
  creates a new app with a new suffix.
- **A project switches to the Fly pair while an older start script's `id`
  is carried over** (M1 keeps `id` on an open record): the Fly scripts
  ignore that `id` for naming and refuse it for destroying unless it has
  their own shape.
- **The Mac crashes or the script is killed**: the app stays on Fly and the
  task shows Left running (M1). With `AUTO_STOP=stop` the Machine stops once
  no traffic reaches it, so only storage is billed until Stop. With
  `AUTO_STOP=off` it keeps running and billing until Stop.
- **Idle Machine**: with the default the Machine stops after a few idle
  minutes and the next request through the link wakes it, which takes a few
  seconds and loses in-memory state. `AUTO_STOP=off` avoids that.
- **Archiving or removing a task** runs the stop copy (M1). A failed stop
  leaves the entry in "Left running from removed tasks".
- **Two tasks at once** get different `HARNESS_ENV_NAME`s, ports and app
  names.
- **The app is destroyed from outside** (`fly apps destroy` by hand, the
  dashboard): the loop sees not-found within 30 s and the environment shows
  Ended.
- **The project has its own `fly.toml`** for production: never used. It
  names the production app and may carry a `release_command` or mounts, and
  a deploy that picked it up by mistake would reach production. A project
  that needs more config edits the generated block in its copy of the
  script.
- **A multi-repo task**: each member with these scripts gets its own app.
- **The local Fly agent** (`fly agent`) keeps running after the script ends.
  It is flyctl's own helper, not a container.

## Approach

### `crates/worktrees`

- New files `crates/worktrees/ready-scripts/fly/start.sh` and `stop.sh`, the
  two scripts above, embedded with `include_str!`.
- New module `src/ready_scripts.rs`, re-exported from `lib.rs`:
  - `pub struct ReadyPair { id: &'static str, label: &'static str, hint:
    &'static str, start: &'static str, stop: &'static str }` and
    `pub fn ready_pairs() -> &'static [ReadyPair]` (one entry, `fly`). Adding
    `sbx` later is a new entry and two files.
  - `pub fn env_phases_untouched(data_dir, repo) -> Result<bool, HooksError>`:
    true when neither start nor stop lists a script, or each lists only its
    canonical file and that file is missing or equals the blank template
    (`script_template`, made `pub(crate)` if needed).
  - `pub fn write_ready_pair(data_dir, repo, pair) -> Result<(), HooksError>`:
    writes `start.sh` and `stop.sh` (temp file plus rename, mode 755 on
    unix), then sets the hooks TOML's start and stop lists to the canonical
    files only, keeping setup and teardown, with `write_hooks_toml`.
  - `pub(crate)` on `script_template` and `write_hooks_toml` if needed.
- Tests: the pair's scripts start with a shebang and a second line that
  begins `# Sends`; `bash -n` passes on each, and `/bin/bash -n` too where
  it exists (cfg(unix)); `write_ready_pair`
  writes both files byte for byte, mode 755, keeps setup and teardown, and
  replaces extra start or stop entries; `env_phases_untouched` is true for a
  new project and for the blank templates, false after an edit; the
  approval fingerprint changes after `write_ready_pair`.
- Script behavior tests (cfg(unix), in `crates/worktrees/tests/`): run the
  scripts with a stub `fly` first on `PATH` (a small shell script that logs
  its arguments and answers from a scenario file) and temp
  `HARNESS_ENV_*` values:
  - stop: `app not found` on destroy and `Could not find App` on status
    give `gone=1`, delete `app-name` and exit 0; a network error on status
    gives exit 1 and no `gone=1`; no `id` and no `app-name` exits 0 without
    calling `fly`; an `id` not shaped `$HARNESS_ENV_NAME-<6 hex>` (for
    example `prod-api`) is never passed to `fly apps destroy`.
  - start: an existing app skips `apps create`; a missing app is created
    and `id=` is written right after; an existing app also writes `id=`; a
    carried-over `id=` of another shape does not change the app name; a
    missing Dockerfile exits 1 before any
    `fly` call; `--no-public-ips`, `--flycast` and `--ha=false` are passed to
    deploy, and no `--depot`; an edit under `.harness/` does not write
    `stale=1`; a status that turns to `Could not find App` gives `gone=1` and
    exit 0; another status error does not; an edit to a tracked file after
    deploy writes `stale=1`; the proxy is gone once the script is killed
    with `kill -9` (the stub proxy exits on stdin EOF, as `--watch-stdin`
    does).
  - The loop intervals are variables the tests shorten
    (`FLY_POLL_SECS`, `STALE_POLL_SECS`, internal, not in the header table).

### `crates/harness-app`

- `src/workspace/ui/center.rs` (`render_hooks_bar`): the **Ready-made** chip
  and its menu, shown when the phase is Start or Stop, using the menu
  pattern already in the sidebar.
- `src/workspace/actions/hooks_edit.rs`: `use_ready_pair(repo, pair_id)`:
  off the UI thread, `env_phases_untouched`; when true, `write_ready_pair`
  then `open_project_hooks(repo, Start)` (which rebuilds the editor, so the
  new text shows); when false, raise the confirm. Note on success: "Fly
  scripts added for {repo}; edit the variables at the top".
- The confirm reuses the dialog card in `src/workspace/ui/dialogs.rs` with a
  new prompt kind (not a `Removal`), text as in Behavior.
- No change to `crates/task-env`, the states, the record or the Environment
  tool tab.

### Docs

- `docs/plans/2026-12-05-task-environments.md`: under Fly, replace "The
  pages read do not name a non-interactive way to create the app" with the
  `fly apps create --org` finding, and mark milestone 4's shape (snapshot,
  flycast, auto-stop, script-side stale).
- `CHANGELOG.md`: an Unreleased line under Added, for example "Ready-made
  Fly start and stop scripts in the scripts editor".

### Files touched

- `crates/worktrees/ready-scripts/fly/start.sh`, `stop.sh` (new)
- `crates/worktrees/src/ready_scripts.rs` (new), `src/lib.rs`,
  `src/hooks.rs` (visibility only)
- `crates/worktrees/tests/fly_scripts.rs` (new) and its stub `fly`
- `crates/harness-app/src/workspace/ui/center.rs`,
  `src/workspace/actions/hooks_edit.rs`, `src/workspace/ui/dialogs.rs`,
  `src/workspace.rs` (the prompt field)
- `docs/plans/2026-12-05-task-environments.md`, `CHANGELOG.md`

## Decisions

Decided by the requester: build the ticket (the request asks to implement
OO-4, which answers its "optional").

Assumptions (not decided by the owner; see `open_questions` for those that
matter most):

1. **Delivery**: a **Ready-made** menu in the scripts editor that writes the
   pair into the project's start and stop scripts, as the plan's "the scripts
   editor offers script pairs to start from". Confirm before replacing
   anything but the blank template. M4 builds the mechanism; M3 adds `sbx`
   as data.
2. **Config**: a minimal `fly.toml` generated in `HARNESS_ENV_DIR` from
   variables at the top of the script, built from the project's
   `Dockerfile`. The project's own `fly.toml` is never used (no
   `FLY_CONFIG` in v1). No compose stacks.
3. **Private path**: `--no-public-ips --flycast`, and `fly proxy` to
   `<app>.flycast` port 80. Flycast goes through Fly's proxy, so an app that
   listens on `0.0.0.0` works (`.internal` needs it to listen on IPv6) and
   auto-start can wake a stopped Machine.
4. **Cost bound**: `AUTO_STOP=stop` by default with `min_machines_running =
   0` and `--ha=false`, so a crashed or forgotten environment costs storage,
   not compute, until Stop. If the real check shows `fly proxy` to flycast
   does not wake a stopped Machine, the default becomes `off` and the header
   says a forgotten app bills until Stop.
5. **App name**: `$HARNESS_ENV_NAME-<6 random hex>`, saved in
   `HARNESS_ENV_DIR` and reported as `id`, so names do not collide across
   Fly accounts and Redeploy reuses the app.
6. **Staleness**: the start script detects it with a git fingerprint every
   5 s; no app code. App-side detection stays unbuilt.
7. **Builder**: flyctl's default (`--depot auto`), as the requester
   answered ("flyctl's default, named in the first line"). The first line
   names both builders that default can pick: Depot, or a builder app in
   the organization. The reviewed draft of this spec pinned `--depot=true`;
   the recorded answer says flyctl's default, and the implementation follows
   the answer.
8. **Gone**: only flyctl's exact not-found messages count as gone, in both
   scripts.
9. **Destroy guard**: stop destroys only a name of the start script's own
   shape, read from `app-name` first.
10. **"Nothing in `fly apps list`"** means neither environment's app name
   is listed. The account's other apps are out of scope and never touched.
11. **Org and region**: `FLY_ORG` default `personal`, region left to flyctl.
12. **Spec location**: `docs/specs/`, as the factory stage asks (M1's is in
    `docs/superpowers/specs/`).
13. **One pull request.**

## Validation

Real Fly checks need the owner's signed-in account and cost a little. Every
check destroys only the apps it created, by their exact names, and confirms
with `fly apps list` that each name is gone.

Confirm first (record the answers in the plan's Fly section):

- [ ] `fly deploy` with `--no-public-ips --flycast` and an `[http_service]`
      leaves only a private IPv6 in `fly ips list -a <app>`.
- [ ] `fly proxy <port>:80 <app>.flycast` serves the app on `localhost`, and
      wakes it after its Machine auto-stopped (else switch the `AUTO_STOP`
      default to `off`, per Decision 4).
- [ ] `-c` with a config in `HARNESS_ENV_DIR` builds the worktree folder.
- [ ] Fly's app name length limit, and that the name rule trims to it.
- [ ] Which builder flyctl's default uses on the owner's organization
      (the deploy output names it), that it matches the first line, and
      whether a `fly-builder-*` app appears after a deploy.

Done when, in an isolated scratch app (never the running Dev app):

- [ ] A real project of the owner's with a Dockerfile runs for two tasks at
      once on Fly, each from the Fly pair chosen in the scripts editor, with
      no containers on the laptop (`docker ps` and OrbStack unchanged).
- [ ] Each link opens on `localhost` and the app has no public address
      (`fly ips list -a <app>` shows no public IP; `https://<app>.fly.dev`
      does not answer).
- [ ] Editing a tracked file shows "stale" within about 5 s; Redeploy
      clears it and the link shows the edit.
- [ ] Stop, then Start, on one task makes a new app and works.
- [ ] Destroying one app by hand shows that environment as Ended within
      about 30 s.
- [ ] Archiving both tasks leaves neither app name in `fly apps list`.
- [ ] Killing a start script (`kill -9`) leaves no `fly proxy` process, and
      the environment shows Left running; Stop closes it and the app is gone.
- [ ] Choosing the pair over edited scripts asks first; Cancel changes
      nothing; Replace writes both and the next Start asks for approval.
- [ ] Unit and script tests above pass.
- [ ] `cargo test` passes in the repo root and, separately, in
      `crates/harness-app`.
- [ ] `crates/worktrees` builds for Windows (clippy cross-check or CI).
- [ ] No `cargo fmt` in `crates/harness-app`.
- [ ] App text has no em-dashes and no Oxford commas.
- [ ] `CHANGELOG.md` has an Unreleased line under Added.
