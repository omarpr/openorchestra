# Task environments M3: `sbx` scripts

Linear OO-3. Milestone 3 of `docs/plans/2026-12-05-task-environments.md`.
Builds on the M1 contract (OO-1, #41): `crates/task-env`, the start and stop
phases in `crates/worktrees/src/hooks.rs`, the Environment tool tab.

## Problem

The owner wants a task's environment to run on Docker Sandboxes cloud
(`sbx --cloud`), so several tasks can each have a running copy of the project
without filling the laptop with containers. M1 built a generic contract: a
project's start and stop scripts run the environment, and the app tracks it.
M1 shipped no real scripts, so today every user must write their own.

This milestone ships a ready-made start and stop pair for `sbx --cloud`, with
a switch for local `sbx`, and lets the scripts editor write it into a project
as a starting point. The user then edits a few values at the top (how to run
the project, which port) and approves the scripts like any other.

The ticket made the shape conditional on the spike: if SSH into a cloud
sandbox carries port forwarding and `rsync`, sync live with a private
`localhost` link. The spike (plan, "`sbx` spike results") found that both
work, so this spec builds **live sync with a private link**. Snapshot with
`sbx cp` and Redeploy, and public links, are not built.

## Behavior

### Offering the pair in the scripts editor

When the scripts editor is open on the **Start** or **Stop** phase, the bar
gains one chip, **Use sbx scripts**, before Clear:

```
omar-harness scripts   [Setup] [Teardown] [Start] [Stop]  [Start with the task]  [Use sbx scripts]  [Clear]  [Done]
```

Tooltip: "Replace start and stop with a ready-made pair that runs the
environment on Docker Sandboxes".

Pressing it:

- **Both scripts untouched.** A phase is untouched when its canonical script
  (`scripts/start.sh` or `scripts/stop.sh`) is missing or is byte-for-byte the
  M1 template (`script_template(phase)`). Opening a phase in the editor writes
  the template at once, so "has content" alone would always be true. When
  both are untouched, the pair is written with no prompt.
- **Either script edited, or a phase lists other scripts.** A confirmation
  opens. Title "Replace start and stop scripts?". Body: "This replaces
  <repo>'s start and stop scripts with the ready-made sbx pair. The current
  ones no longer run. Any you edited are kept as start.sh.prev and
  stop.sh.prev." When a
  phase lists scripts other than the canonical one, the body adds "Other
  scripts listed for start or stop no longer run." Buttons **Cancel** and
  **Replace**.
- **Unsaved edits** to `start.sh` or `stop.sh` in the open editor: nothing is
  written, and the note says "save or discard your edits to start.sh first"
  (or `stop.sh`).
- **Legacy projects** (scripts still in the repo folder; the editor shows the
  move bar): the chip is not shown.

Writing the pair:

- Writes `scripts/start.sh` and `scripts/stop.sh` (mode 755) from the shipped
  files. A previous edited body is first copied to `start.sh.prev` /
  `stop.sh.prev` beside it (overwriting an older `.prev`). A `.prev` file is
  not listed in the TOML, so it never runs.
- Sets the hooks TOML's start list to exactly `["scripts/start.sh"]` and the
  stop list to exactly `["scripts/stop.sh"]`. Setup and teardown are not
  touched.
- Reopens the editor on the Start phase so the user sees the new script, with
  the note "sbx scripts written. Set RUN_CMD and APP_PORT at the top of
  start.sh".
- Changes the approval fingerprint whenever the scripts or the start and
  stop lists change, so the next Start asks for approval again. That is
  wanted: the user approves the scripts that send code off the Mac.
  Approval follows content: writing the identical pair over an approved
  copy of it changes nothing, and keeps the approval.
- Does not touch open environment records. A running environment keeps
  running, and its Stop still runs the copy taken at its Start.

### What the scripts do

Each script's first comment line, right after the shebang (the shebang must
stay on line 1), says what it sends where:

- `start.sh` line 2: `# Sends a copy of this worktree (except git-ignored
  files) to a Docker Sandboxes sandbox and runs the project there: in Docker's
  cloud on your Docker account by default, or in a VM on this Mac with
  SBX_CLOUD=0. Values named in SBX_SECRETS go to Docker's secret store, not
  into the sandbox.` (wrapped over the following comment lines as needed; the
  sentence starts on line 2).
- `stop.sh` line 2: `# Sends only delete requests for this environment's
  sandbox and its secrets to Docker Sandboxes. Sends no code.`

The header comment that follows line 2 also says, in plain words: files in
`SYNC_ALSO` leave the Mac as they are; `SBX_SECRETS` only covers outbound HTTP
requests to the named hosts (see Secrets); global `sbx` service secrets (set
with `sbx secret set github` and the like) already reach every sandbox; and
`set-custom` is experimental in `sbx` (tested with v0.55.0).

Then a short block of settings the user edits, all with defaults:

| Variable | Default | Meaning |
| --- | --- | --- |
| `SBX_CLOUD` | `1` | `1`: cloud sandbox. `0`: local `sbx` VM on this Mac. |
| `RUN_CMD` | empty | Command that runs the project, in the synced folder inside the sandbox. Empty: `docker compose up --build --remove-orphans` when the worktree has `compose.yaml`, `compose.yml`, `docker-compose.yaml` or `docker-compose.yml`; otherwise start fails with `note=set RUN_CMD in start.sh`. |
| `APP_PORT` | empty | The port the project listens on inside the sandbox. Required: empty fails with `note=set APP_PORT in start.sh`. |
| `SBX_CPUS` / `SBX_MEMORY` | `2` / `4g` | Sandbox size. 2 vCPU / 4 GB is the "small" shape, $0.14 an hour at list price. |
| `SBX_TTL` | `30m` | Idle lifetime of a cloud sandbox (`--on-timeout delete`). |
| `SYNC_ALSO` | empty | Space-separated git-ignored paths to send anyway, such as `.env`. Sent as they are. |
| `SBX_SECRETS` | empty | Space-separated `NAME=host` or `NAME=host:Header` entries. Each stores the value of `NAME` in `sbx`'s secret store for this sandbox only; inside the sandbox `NAME` holds a placeholder that the `sbx` proxy swaps for the real value on requests to `host` (in `Header`, default `Authorization: Bearer <value>`). |

The stop script has no settings: it reads what start recorded.

### Secrets

`SBX_SECRETS` uses `sbx secret set-custom`. The real value never enters the
sandbox: the sandbox sees a placeholder, and the `sbx` proxy puts the real
value into the named header of outbound requests to that exact host. Example:
`SBX_SECRETS="CF_API_TOKEN=api.cloudflare.com"`.

- **Where the value comes from, on the Mac**: the variable `NAME` in the
  script's environment when set, else a `NAME=value` line in
  `$HARNESS_WORKTREE/.env` (surrounding single or double quotes removed).
- **Checked before anything is created**: every name must have a value, every
  host must be a plain DNS name (no IP, no wildcard, no scheme or path: cloud
  takes exact names only), and no name may be defined in a file that will be
  sent: a file listed in `SYNC_ALSO`, or `$HARNESS_WORKTREE/.env` when git
  does not ignore it (sync sends every file git does not ignore, so a
  non-ignored `.env` leaves the Mac even outside `SYNC_ALSO`). Otherwise
  start fails with a note before `create`, so the environment shows Failed
  with nothing to clean up:
  `note=set CF_API_TOKEN in .env or the environment (SBX_SECRETS)`,
  `note=SBX_SECRETS host must be a DNS name: <entry>`,
  `note=CF_API_TOKEN is in SBX_SECRETS and in synced .env; remove one`.
  `.env` is not dropped from the sync to make room: a project that commits a
  `.env` of public values still needs it sent. "Not ignored" is
  `git check-ignore -q .env` failing in the worktree.
- **Stored right before `create`**, only when a new sandbox is made (a
  secret stored on a running sandbox never reached it, implementer finding
  5; a changed value or a name added later needs a new sandbox, Stop then
  Start, and start says so on a reused one). Leftovers in the record are
  removed first, and the stored ones again if `create` fails:
  `printf '%s' "$value" | sbx [--cloud] --no-input secret set-custom
  --sandbox <env-name> --name <env-name>-<lowercased NAME> --host <host>
  --env NAME --placeholder <sbx-oo-random> [--header <Header>]
  --value-stdin` (secret commands take the name, finding 4). Always `--sandbox`, so nothing is
  stored account-wide. Always an explicit `--name`, so two names for one host
  do not replace each other. Always `--value-stdin`: the value is never in
  `argv`, the report file or the Start tab's output.
- **Recorded** in `$HARNESS_ENV_DIR/sbx-secrets` (one `name host
  placeholder` per line, no values), written before the first `set-custom`,
  so stop can remove them. They outlive the sandbox (finding 5), so stop
  removes them, and start removes them itself when it finds the sandbox
  gone (Stop does not run for Ended).
- **Given to the project**: `RUN_CMD` runs with each `NAME` exported as its
  placeholder (how the placeholder reaches the SSH session is implementer
  check 5). With compose, `${NAME}` in the compose file then passes the
  placeholder into the container.
- **Limits** (header comment): only HTTP headers on requests to the named
  host. A value the project uses itself (a database password, a signing key,
  a key it checks on incoming requests) cannot be a placeholder; send it with
  `SYNC_ALSO` (it leaves the Mac in the clear) or leave it out.
- **Local mode** stores the secrets the same way (without `--cloud`), but the
  VM mounts the whole worktree, so a `.env` there is readable inside the VM
  anyway. Header comment says so.

### Start, cloud (`SBX_CLOUD=1`)

1. **Record the mode** in `$HARNESS_ENV_DIR/sbx-mode` (`cloud`) before
   anything is created, so stop knows where to look.
2. **Find or create the sandbox.**
   - If `$HARNESS_ENV_FILE` has an `id=` (Redeploy, or Start on a Failed or
     Left running record, which keep it) and `sbx --cloud ttl --json <id>`
     finds it, reuse it. A stopped one is reused too (connecting wakes it):
     the user pressed Start.
   - Else, if `sbx --cloud ls --json` lists a sandbox named
     `$HARNESS_ENV_NAME`, reuse its ID and report it. This closes the gap of
     a start killed between `create` and writing `id=`.
   - Else store the `SBX_SECRETS` first (see Secrets; their checks ran
     before step 1), because sbx applies them only when a sandbox starts:
     `sbx secret set-custom --sandbox "$HARNESS_ENV_NAME"` with the value on
     stdin. Cloud passes an explicit `--name <env>-<var>`; local mode omits
     it. Then create it: `sbx --no-input --cloud create --name
     "$HARNESS_ENV_NAME" --cpus "$SBX_CPUS" --memory "$SBX_MEMORY" --ttl
     "$SBX_TTL" --on-timeout delete shell`, and append `id=<sbx_...>` to
     `$HARNESS_ENV_FILE` at once. From then on, use only the ID, never the
     name. A reused sandbox gets no secrets: start says a name added since
     needs Stop, then Start.
3. **Open one SSH connection** as a `ControlMaster`, through the script's own
   `ssh -F` config (never `sbx --cloud setup ssh`, which edits
   `~/.ssh/config`). Its `ProxyCommand` is `sbx --cloud ssh-connect '%r' %h
   %p`. It carries `-L $HARNESS_ENV_PORT:localhost:$APP_PORT`, and every
   `rsync` and remote command goes through it. The link is
   `http://localhost:$HARNESS_ENV_PORT`, private to the Mac.
4. **Prepare the sandbox**: install `rsync` with `sudo apt-get install -y
   rsync` when missing (about 13 s on a new sandbox).
5. **First sync**, then **run the project**: end any copy of the project a
   previous start left running in the sandbox, then run `RUN_CMD` in the
   synced folder over the SSH connection, with its output in the Start tab.
   A Redeploy never leaves two copies running (the inner port would be
   taken).
6. **Live sync** until the script ends (see Sync below).
7. **Watch the sandbox** while running (see Expiry and failures).

### Sync

- **What is sent**: the worktree minus `.git/`, `.harness/` and everything git
  ignores, plus the paths in `SYNC_ALSO` (a file inside an ignored folder
  too). rsync gets that list of files (`--files-from`), so a git-ignored path
  is never read as a pattern, and the list it records is the list it sent.
  Empty folders are not sent. Deletions are mirrored for files
  start sent before (it keeps their list in `$HARNESS_ENV_DIR/sbx-sent`), so
  what the sandbox makes itself (`node_modules`, `dist/`) survives a sync
  even when the Mac has no such folder (finding 8).
- **When**: a poll every 2 s looks for files changed since the last sync
  started. On a change, `rsync -a --force` runs over the SSH connection (`--force`
  so a file can replace a folder of the same name), then one
  `rm` in the sandbox for files that left the list (a few seconds). An edit made while a sync runs is picked up by the next poll.
- **Stale**: when a change has waited more than 5 s without a successful sync
  (sync failed, hangs on the gateway, or SSH is reconnecting), append
  `stale=1`. Append `stale=0` only after a sync that started after the latest
  change succeeded. A sync that normally takes 1 s never flashes the marker.

### Expiry and failures (cloud)

While connected, every 30 s the script reads `sbx --cloud ttl --json <id>`
(this does not move the deadline):

- **`not found`** (the literal "not found" message): the sandbox is gone.
  Remove its secrets, append an empty `id=` and `gone=1` (and remove
  `sbx-mode` unless a secrets record is left, as Stop step 5 does), close the
  SSH connection and exit 0. The task shows **Ended**.
- **Stopped** (`"stopped":true`): something outside stopped it. Do not
  reconnect (that would wake it and its billing). Append `note=sandbox was
  stopped outside openOrchestra; Stop removes it`, close the SSH connection
  and exit 1. The task shows **Left running** with the ID, and Stop deletes
  it.
- **Running**: append `expires=<now + max_remaining_seconds>`, the 24-hour
  ceiling. While a client is connected the TTL keeps sliding, so
  `expires_at` is not when the sandbox ends.
- **Any other failure** (network, sign-in, a message that is not "not
  found"): unknown. Never `gone=1`. Keep going and try again next poll.

When the SSH connection drops, the script reconnects with backoff (2, 4, 8,
16, then every 30 s), with `note=reconnecting to the sandbox (attempt N)`.
Before each attempt it reads `ttl --json`: `not found` and stopped go to the
handling above. While disconnected it reports the real `expires=` from
`expires_at` (the deadline no longer slides), or an empty `expires=` when
`ttl` cannot be read. On reconnect it switches back to the ceiling and clears
the note. If the sandbox idles out while the script cannot reach it, the next
`ttl` says `not found` and the environment shows Ended.

### Ending the script

- The script traps `EXIT`, `HUP`, `INT` and `TERM`. Ending the Start tab
  (Stop, Redeploy, archive) sends `HUP`. The trap closes the SSH master
  (`ssh -O exit`) and kills it and the sync loop. It does not delete the
  sandbox: Stop does that, and Redeploy reuses it.
- **`kill -9` of the script** cannot run a trap. A small watchdog started
  beside the master checks every 2 s that the script's PID is alive, and when
  it is not, it closes the master and exits. With no client left, the
  sandbox's TTL stops sliding and it deletes itself `SBX_TTL` later. This
  bounds a paid sandbox that nobody knows is running.
- The `ControlPath` is a short path made with `mktemp` under `/tmp` (macOS
  socket paths are limited to 104 bytes; `$HARNESS_ENV_DIR` is too long). A
  stale socket left from a killed run is removed before the master starts.

### Stop

1. Read the mode from `$HARNESS_ENV_DIR/sbx-mode` (absent: cloud) and the ID
   from the last `id=` line of `$HARNESS_ENV_FILE`. With no ID and no
   `sbx-mode`, start ended before it stored or created anything (sbx missing
   or signed out, say): print that, append `gone=1` and exit 0 without
   calling `sbx`. With no ID, look up
   `$HARNESS_ENV_NAME` in `sbx --cloud ls --json`. If the lookup succeeds and
   finds nothing, nothing was created: append `gone=1` and exit 0. If the
   lookup fails, exit 1 without `gone=1`.
2. Run `sbx --no-input --cloud rm --force <id>` (`--force` because the start
   script's SSH connection may be open). A "not found" counts as success.
   Retry other failures every 5 s.
3. Poll `sbx --cloud ttl --json <id>` every 3 s until it says "not found". An
   exit 0 from `rm` does not prove deletion.
4. Only then, for each line of `$HARNESS_ENV_DIR/sbx-secrets`, remove that
   secret with `sbx --no-input [--cloud] secret rm --sandbox <env-name> <name>
   -f` (`--placeholder <ph>` in place of `<name>` locally), always scoped with
   `--sandbox` (never touching a global secret), and treat "not found" as
   success. Sandbox secrets do not go with the sandbox (finding 5), so this
   step is required. Each is tried 3 times. A secret that still cannot be
   removed is printed in the Stop tab and stays on record for the next Start
   or Stop, but does not hold back `gone=1`: it is scoped to a sandbox that no
   longer exists. The record goes once all are removed. While the sandbox is
   still there, its secrets stay on record.
5. Then append an empty `id=` and `gone=1`, remove `sbx-mode` unless a
   secrets record is left, and exit 0. The app carries the last `id=` into
   the next launch and keeps `$HARNESS_ENV_DIR`; the empty `id=` clears the
   ID, so a later Start that fails before making anything shows Failed (not
   Left running) and leaves step 1 nothing to do. Every `gone=1` stop reports
   (step 1 too) works this way.
6. The whole stop has a 100 s budget, under the app's 120 s `STOP_TIMEOUT`
   (`crates/task-env/src/stop.rs`), and `rm` alone may wait 60 s. When the
   budget runs out with the sandbox still found, or its state unreadable, stop
   prints why and exits 1 without `gone=1`. The environment stays Left running
   with its ID, and another Stop can retry. The budget can be shortened for
   tests through an environment variable (`OO_SBX_STOP_BUDGET`).

The start script, if still running, notices the deletion at its next poll and
exits; the app ends the Start tab either way.

### Local (`SBX_CLOUD=0`)

The local `sbx` VM mounts the worktree live at the same path and publishes
ports on `127.0.0.1`, so there is no SSH, no `rsync` and no staleness.

- Start records `local` in `sbx-mode`, then reuses the sandbox named
  `$HARNESS_ENV_NAME` if `sbx ls --json` lists it, else creates it with
  `sbx --no-input create --name "$HARNESS_ENV_NAME" --cpus "$SBX_CPUS"
  --memory "$SBX_MEMORY" -p "127.0.0.1:$HARNESS_ENV_PORT:$APP_PORT" shell
  "$HARNESS_WORKTREE"`, and reports `id=<name>` (local commands take the name).
- It stores `SBX_SECRETS` with `--sandbox <name>`, then runs `RUN_CMD` in
  the worktree path with `sbx exec` in the foreground, after ending any copy
  a previous start left running. The project must listen on `0.0.0.0` inside
  the VM for the `-p` publish to reach it (header comment says so).
- Every 30 s it checks `sbx inspect` (local sandboxes have no TTL, so no
  `expires=`): "not found" gives `gone=1`, exit 0; stopped gives a note and
  exit 1.
- Stop: `sbx --no-input rm --force <name>`, then poll `sbx inspect` until "not
  found", within the same budget.
- This takes no load off the laptop. It is a variant for trying the scripts
  without the cloud, not the goal.

### Edge cases

- **Redeploy**: the tab ends (trap closes SSH), start runs again with the
  carried `id=`, reuses the sandbox, syncs and restarts the project.
- **Start after Ended or Stopped**: the report file has no ID (the record
  was closed), so a new sandbox is created.
- **Sandbox hit the 24-hour ceiling**: `ttl` says not found, so Ended. The
  next Start makes a new one.
- **Gateway flaky**: handled by reconnect with backoff; the link fails while
  disconnected and `stale=1` shows if edits wait.
- **`sbx` not installed or not signed in**: start fails with `note=` naming
  the cause (`sbx not found on PATH` / the `sbx` error's first line) before
  creating anything, so the environment shows Failed, not Left running.
- **`RUN_CMD` exits**: the script treats it as the project stopping, appends
  `note=the project exited (status N)`, and exits 1 (Left running, with the
  ID, so Stop removes the sandbox).
- **Two tasks of one project**: each environment has its own name, port,
  sandbox, control socket, state folder and sandbox-scoped secrets. Nothing
  is shared.
- **A secret's value changes on the Mac, or a name is added**: sbx applies
  secrets when a sandbox is made, so a reused sandbox (Start with a carried
  ID, Redeploy) keeps the old ones and start says so. Stop, then Start makes
  a new sandbox with the new values (implementer finding 5).

## Approach

### Files

- `crates/worktrees/src/ready_made/sbx-start.sh` and
  `crates/worktrees/src/ready_made/sbx-stop.sh` (new): the scripts, as real
  files, included with `include_str!` so `bash -n` and `shellcheck` can check
  them.
- `crates/worktrees/src/ready_made.rs` (new):
  - `pub struct ScriptPair { pub key: &'static str, pub label: &'static str,
    pub start: &'static str, pub stop: &'static str }` and
    `pub const READY_MADE: &[ScriptPair]` with the one `sbx` entry. Fly
    (milestone 4) adds an entry, and the bar renders one chip per entry.
  - `pub fn pair_needs_confirm(data_dir, repo) -> Result<bool, HooksError>`:
    false only when both canonical scripts are missing or equal to their
    template and each phase lists nothing but the canonical script.
  - `pub fn write_script_pair(data_dir, repo, pair) -> Result<(), HooksError>`:
    the `.prev` copies, the two scripts at mode 755, and the TOML lists, as
    described above. Only writes under `data_dir`.
- `crates/worktrees/src/hooks.rs`: make `script_template` reachable from
  `ready_made.rs` (`pub(crate)`), and expose whatever small TOML helper the
  writer needs. No change to the templates, phases or fingerprint.
- `crates/worktrees/src/lib.rs`: `mod ready_made` and its exports.
- `crates/harness-app/src/workspace/ui/center.rs` (`render_hooks_bar`): the
  chip on Start and Stop, not on legacy projects.
- `crates/harness-app/src/workspace/actions/hooks_edit.rs`: the action
  (unsaved-edits check, confirm or write, reopen on Start, the note).
- The confirmation: reuse the existing confirm dialog pattern
  (`Removal`/`request_removal` in `src/workspace.rs` and `ui/dialogs.rs`), as
  a new variant or a sibling prompt, whichever fits the code.
- `CHANGELOG.md`: an Unreleased line under Added.

The scripts are Bash and must run on macOS's `/bin/bash` 3.2 (no associative
arrays, no `mapfile`, no `${var,,}`) and on Linux. Mac `rsync` is
`openrsync` (protocol 29); use only flags it accepts (`-a`, `--force`,
`--files-from`, `-e`). macOS has no `fswatch` by default, so change
detection is the 2 s poll, for example a `find` for files newer than a stamp
file touched at the start of each sync, pruning `.git`, `.harness` and the
ignored directories (directory mtimes catch deletions). The ignored paths
come from `git ls-files -o -i --exclude-standard --directory`, each escaped
for `find -path`, and a folder that is or holds a `SYNC_ALSO` path is not
pruned. JSON from `sbx` is read with `jq` when it is on `PATH` (`/usr/bin/jq` on
current macOS), else a `sed` fallback for the few fields used. That fallback
cannot check JSON, so without `jq` only an empty list (`[]`, `null` or
nothing) proves no sandbox is left under the name: Stop then asks for `jq`
rather than report Ended, and Start makes no sandbox (whose first step
removes the secrets an earlier one under the name uses) and keeps the secrets
after a failed create.

### Checks the implementer does first (unknowns in the plan)

Read-only where possible. Creating cloud sandboxes during the build is fine
(small, short `--ttl`, removed after), and `sbx --cloud ls` must be empty when
done.

1. **The SSH config block and gateway host key.** `~/.ssh/sandboxes/` does
   not exist on this Mac now. Find what `sbx --cloud setup ssh` writes by
   running it with `HOME` set to a scratch folder. If it needs the real
   `HOME` (sign-in hidden), ask the owner before running it there, since it
   edits `~/.ssh/config`. Then:
   - If it writes a known gateway key or `@cert-authority` line, ship that in
     the script's config (or the way to fetch it).
   - Otherwise, find out whether `sbx --cloud ssh-connect` already
     authenticates the gateway (for example over TLS to the API). If it does,
     use `StrictHostKeyChecking=accept-new` with a `UserKnownHostsFile` in
     `$HARNESS_ENV_DIR` and a fixed `HostKeyAlias`. If neither holds, this is
     trust on first use per environment: write it in the script's header
     comment and in the PR description, so the owner sees it.
   - Note where `ssh-connect` keeps its certificates (`~/.ssh/sandboxes/<id>/`
     in the spike). That folder is `sbx`'s own and acceptable; the user's
     `~/.ssh/config` is not touched.
   - Note where `sbx` keeps its sign-in (a file under `HOME`, or the
     Keychain). The real-service Validation runs in a scratch app with its
     own `HOME`, which hides Keychain logins; find how scripts run by that
     app reach the owner's `sbx` sign-in (for example by keeping the real
     `HOME` for the script while the app's state stays isolated, or by
     linking `sbx`'s config folder as is done for `gh`), and write it in the
     PR.
2. **How `create` prints the `sbx_...` ID.** Parse it from the output, or fall
   back to `ls --json` by name.
3. **The `ttl --json` field names** (`stopped`, `expires_at`,
   `max_remaining_seconds` in the spike). The not-found path was checked
   during this spec: exit 1, stderr `error: sandbox '<id>' not found`.
   `sbx --cloud ls --json` with nothing returns `[]`.
4. **The local `sbx ls --json` / `inspect` outputs** for the local switch.

Secrets (all with a dummy value such as `oo-check-<random>`, scoped to a
throwaway sandbox, removed after; never a real secret, never unscoped):

5. **`set-custom --sandbox <sbx_id> --env NAME` on a running sandbox.** Does
   cloud `--sandbox` take the `sbx_` ID (else the name, read once from `ls
   --json`)? Does a secret set after the sandbox started take effect (the help
   says "when a sandbox starts")? Does `NAME` appear in an SSH session's
   environment? Fallbacks, in order: read the placeholder from `sbx [--cloud]
   secret ls --json --sandbox <id>` and export it for `RUN_CMD`; if secrets
   only apply at sandbox start, store them before the sandbox first runs
   (create with no agent start, if `sbx` allows it) or restart the sandbox
   once after storing them on a new sandbox. Write which one held in the PR.
6. **Are sandbox-scoped secrets deleted with the sandbox?** Check with
   `sbx --cloud secret ls --json` after `rm`. Either way stop removes them
   (Stop step 2); the result decides only whether that step is a safety net.
7. **Does the proxy swap the placeholder for traffic from a compose
   container**, not only the sandbox shell? Test with a request to a host that
   echoes headers (one the account's cloud network policy allows). If it does
   not, the header comment says secrets reach only processes run directly by
   `RUN_CMD`, and the PR says so.
8. **Secret name rules**: what characters `--name` accepts; derive
   `<env-name>-<NAME>` to fit (lowercase, `-` for anything else).

The check project (Decision 21: this repo, its `web/remote` Vite app):

9. **Can the cloud `shell` image run `web/remote`?** In a throwaway sandbox
   with a synced copy of this worktree:
   - Is `node` in the `shell` image, and does `corepack` give the pinned
     `pnpm@12.21.0` (`packageManager` in `web/remote/package.json`)? If not,
     what is the smallest install step (it goes in `RUN_CMD`, not in the
     shipped scripts).
   - Does `pnpm install --frozen-lockfile` in `web/remote` finish under the
     account's cloud network policy, including the build steps
     `pnpm-workspace.yaml` allows (`esbuild`, `@tailwindcss/oxide`)?
     `node_modules/` is git-ignored, so the sandbox keeps its own between
     syncs.
   - Expected values, to confirm or correct:
     `RUN_CMD='cd web/remote && corepack enable && pnpm install
     --frozen-lockfile && pnpm dev --host 0.0.0.0 --port 5173 --strictPort'`
     and `APP_PORT=5173`. `--host 0.0.0.0` so the forward to `localhost`
     reaches Vite whether it resolves to `127.0.0.1` or `::1`. Each task has
     its own sandbox, so both use 5173 inside; the Mac side is each
     environment's own `$HARNESS_ENV_PORT`.
   - The whole worktree is sent (about 21 MB of tracked files; `target/`,
     `node_modules/` and `.harness/` are git-ignored), not only
     `web/remote`.
   - If the policy blocks something, the header comment points to
     `sbx --cloud policy`, and the PR says what the owner must allow.
   - Docker inside a cloud sandbox (the compose default) is not exercised by
     this project; check 7's throwaway compose container is the only
     real-service run of it.

## What the implementer found

Checked on 2026-12-05 with `sbx` v0.55.0. The read-only checks ran first.
Then, with the owner's go-ahead, one throwaway cloud sandbox ran (1 vCPU,
2 GB, `--ttl 15m --on-timeout delete`, removed by the stop script
afterwards), with a dummy secret value. Not checked: the compose path
(Decision 23, check 7) and whether a secret stored *before* `create`
reaches the sandbox, which takes a second sandbox (see 5).

1. **SSH and the host key.** `sbx --cloud setup ssh` (run with a scratch
   `HOME`) writes only `Include ~/.ssh/sandboxes/config` into
   `~/.ssh/config` and a `Match` block with `HostName sbx_gateway`,
   `HostKeyAlias sbx_gateway`, per-sandbox key and certificate files under
   `~/.ssh/sandboxes/%r/`, `UserKnownHostsFile ~/.ssh/sandboxes/known_hosts`
   and `ProxyCommand sbx --cloud ssh-connect '%r' %h %p`. Start writes the
   same block into a config file of its own (`ssh -F`) and never touches
   `~/.ssh/config`; that config connects without `setup ssh` (checked).
   `ssh-connect` writes the gateway's host key to
   `~/.ssh/sandboxes/known_hosts` when it makes a sandbox's certificate, so
   start checks against that file (`GlobalKnownHostsFile`) and falls back to
   trusting the key on first use, pinned in `$HARNESS_ENV_DIR/known_hosts`,
   only when the file is missing. Absolute `$HOME/.ssh/sandboxes/...` paths,
   because ssh expands `~` from the account while `sbx` uses `$HOME`.
2. **Sign-in lives in the Keychain.** With a scratch `HOME`, `sbx` says
   `error: not signed in to Docker` (exit 1). Linking the scratch
   `HOME`'s `Library/Keychains` to the real one is enough for `sbx --cloud
   ls` to work. A scratch app for Validation needs that link.
3. **Outputs.** `create` prints only the ID (`sbx_...`) on stdout, the rest
   on stderr. `ttl --json` has `stopped`, `expires_at` (empty while
   stopped), `expires_in_seconds` and `max_remaining_seconds`; the TTL
   slides while a connection is open. `ls --json` entries have `id`, `name`
   and `status`; empty is `[]`. Cloud `inspect --json` has `state`, not
   `status` (local mode reads either). `ttl` of a missing sandbox prints
   `sandbox '<id>' not found` (exit 1). `stop` then any connection wakes a
   sandbox (about 100 s here).
4. **Cloud `secret` commands take the sandbox's name, not its ID**:
   `secret rm --sandbox sbx_...` fails with `sandbox name cannot contain
   underscores`. Start and stop pass `--sandbox "$HARNESS_ENV_NAME"`. A
   name works before a sandbox of that name exists. A cloud secret rm that
   finds nothing says `secret "<sandbox>:<name>": sbxcloud: not found`
   (exit 1), counted as removed.
5. **Secrets.** Cloud accepts a fixed `--placeholder` (start uses
   `sbx-oo-<random>`, kept per secret in `sbx-secrets`, no values). The
   `--env` name does not appear in an SSH or `exec` session, so start
   exports `NAME=<placeholder>` for `RUN_CMD` itself. A secret stored on a
   running sandbox never took effect: the proxy neither swapped the
   placeholder nor set the header, also after a `stop` and wake. Sandbox
   secrets outlive the sandbox (still listed after `rm`), so stop's removal
   is needed, not only a safety net; stop's `secret rm` was checked. So
   start stores secrets right before `create` (the spec's fallback "store
   them before the sandbox first runs"), removes them again if `create`
   fails or the sandbox is found gone, and on a reused sandbox only says
   that a secret added since needs a new sandbox. `set-custom` with a name
   that exists replaces it (checked). Whether a secret stored before
   `create` is swapped is not checked yet: the Validation secrets check
   decides it.
6. **The project runs detached** in the sandbox (`setsid`, output in
   `~/.oo-env/run.log`, status in `~/.oo-env/run.status`), and the Start tab
   follows its log. Checked: it outlives the SSH session (a Redeploy found
   and ended the previous copy), a killed SSH connection reconnects and the
   link answers again in about 3 s, and deleting the sandbox under a
   running start gives `gone=1` and exit 0 within one poll.
7. **`web/remote` in the `shell` image.** The image (Debian, arm64) has no
   node. With the account's policy nodejs.org and the npm registry are
   reachable, and this `RUN_CMD` worked, Vite answering on the link:
   `RUN_CMD='set -e; A=$(uname -m); case $A in aarch64) A=arm64 ;; x86_64)
   A=x64 ;; esac; if [ ! -x ~/.node/bin/node ]; then F=$(curl -fsSL
   https://nodejs.org/dist/latest-v24.x/SHASUMS256.txt | grep -o
   "node-v[0-9.]*-linux-$A.tar.gz" | head -n 1); mkdir -p ~/.node; curl
   -fsSL "https://nodejs.org/dist/latest-v24.x/$F" | tar -xz -C ~/.node
   --strip-components=1; fi; export PATH=~/.node/bin:$PATH
   COREPACK_ENABLE_DOWNLOAD_PROMPT=0; cd web/remote && corepack enable &&
   pnpm install --frozen-lockfile && pnpm dev --host 0.0.0.0 --port 5173
   --strictPort'`, `APP_PORT=5173`.
8. **Sync deletions.** `rsync --delete` with git's ignored paths excluded
   would delete what the sandbox makes in an ignored folder the Mac does
   not have (`dist/`). Start instead keeps the list of files it sent
   (`$HARNESS_ENV_DIR/sbx-sent`) and deletes in the sandbox only files that
   left that list. Checked on the sandbox: a new file arrives in about 3 s,
   a deleted folder is gone in about 4 s, `dist/` and `node_modules` stay.
9. **Test hooks.** Besides `OO_SBX_STOP_BUDGET`, start reads `OO_SBX_POLL`,
   `OO_SBX_TICK`, `OO_SBX_STALE_AFTER`, `OO_SBX_BACKOFF_MAX`,
   `OO_SBX_CONNECT_WAIT` and `OO_SBX_SYNC_TIMEOUT`, and stop reads
   `OO_SBX_STOP_RETRY` and `OO_SBX_STOP_POLL`.

## Decisions

Decided by the ticket and the spike:

1. **Live sync with a private `localhost` link.** The ticket's own condition
   (SSH carries forwarding and `rsync`) was met by the spike. The owner may
   still overrule it.
2. **No public link** (`sbx port publish`) and no snapshot mode.
3. **Delete on timeout**, not stop: a stopped sandbox wakes on any connection,
   so a retry would quietly resume billing.
4. **IDs, not names**, after create (names sometimes failed to resolve right
   after create). The name is used only to find an orphan.
5. **Stop treats only "not found" as gone**, after `rm --force`.

Decided by the requester (answers to the first draft's questions):

6. **The local switch is a variable** (`SBX_CLOUD=1`) at the top of
   `start.sh`, not a second pair or an editor choice. Stop needs no switch:
   it reads the mode start recorded.
7. **Existing content**: when `start.sh` or `stop.sh` has the user's own
   edits, confirm, replace, and keep `.prev` copies. Untouched scripts
   (missing or byte-equal to the template) are replaced without asking.
8. **Secrets use `sbx`'s secret store as well as `SYNC_ALSO`**: the
   `SBX_SECRETS` setting stores values with `sbx secret set-custom`, scoped
   to the sandbox, and stop removes them. `SYNC_ALSO` stays for values the
   proxy cannot cover.

Decided by the requester (answers to the second draft's questions):

9. **A name in both `SBX_SECRETS` and a synced file is refused**: start
   fails with a note before `create`, so nothing is created. The synced file
   is not rewritten to hold the placeholder. Each sync checks again (a
   branch switch can stop git ignoring `.env`) and sends nothing while a
   synced file defines the name.

Assumptions (not decided by the requester):

10. The spec lives in `docs/specs/`, as the factory asks (M1's is in
    `docs/superpowers/specs/`).
11. One pull request.
12. **Placement of the offer**: one chip on the editor bar while Start or
    Stop is open, writing both scripts as a pair. No menu until a second pair
    (Fly) exists, though the code is a list. Other scripts listed in the
    start or stop phase are dropped from the list on replace.
13. **Project-specific values** are variables at the top of `start.sh`:
    `RUN_CMD` (with compose detection as the default), `APP_PORT`
    (required), `SBX_CPUS=2`, `SBX_MEMORY=4g`, `SBX_TTL=30m`, `SYNC_ALSO`,
    `SBX_SECRETS`.
14. **Sync**: a 2 s poll (no `fswatch` dependency), git-ignored files and
    `.git`/`.harness` excluded, `SYNC_ALSO` for exceptions such as `.env`.
15. **Secret details**: `NAME=host[:Header]` entries; value from the script's
    environment, else `$HARNESS_WORKTREE/.env`; always `--sandbox`, an
    explicit `--name` and `--value-stdin`; checked before `create`; stored right
    before `create` only (a reused sandbox gets none, see implementer
    finding 5); recorded without values for stop.
16. **"First line"** means the first line after the shebang.
17. **Timings**: poll `ttl` every 30 s while connected, reconnect backoff 2 s
    to 30 s, stale after 5 s, stop budget 100 s, watchdog every 2 s.
18. **`RUN_CMD` exiting** ends the start script with exit 1 (Left running),
    so a crashed project does not leave a silent sandbox.
19. **Gateway host key**: checked against the key `sbx ssh-connect` writes
    to `~/.ssh/sandboxes/known_hosts` (implementer finding 1); trust on
    first use per environment only when that file is missing, flagged in
    the PR.
20. App text: "Use sbx scripts", "Replace start and stop scripts?",
    "Replace", "Cancel", "sbx scripts written. Set RUN_CMD and APP_PORT at
    the top of start.sh", "save or discard your edits to start.sh first".

Decided by the requester (answer to the third draft's question):

21. **The real-service check runs on this repo** (`omarpr/openorchestra`),
    its `web/remote` Vite app, as the test subject for the ticket's "Done
    when". The repo is already public, so sending it to Docker's cloud
    exposes nothing new. `RUN_CMD` and `APP_PORT` are settled by implementer
    check 9 (expected: pnpm dev on 5173). What the check does to the repo:
    - Two temporary tasks, so two worktrees and branches, removed when the
      tasks are archived.
    - A copy of its files (minus git-ignored ones) sent to Docker's cloud on
      the owner's Docker account, in two small sandboxes billed by the hour
      (cents in total) and deleted at the end.
    - No edit to tracked files or to `.git/info/exclude` (shared with the
      owner's main checkout): the scripts and their settings live in the
      scratch app's data folder (`<scratch HOME>/.openorchestra/hooks/<repo>/`),
      never in the owner's own.

Assumptions that follow from Decision 21:

22. **A non-ignored `.env` counts as synced** for Decision 9's refusal. Sync
    sends every file git does not ignore, so a secret's value in a `.env`
    git tracks or does not ignore would reach the sandbox even outside
    `SYNC_ALSO`; start refuses it the same way. Found while applying
    Decision 21: this repo's `.gitignore` does not ignore `.env`.
23. **The compose default is not proven on the real service** by the check
    project, which has no compose file (so "no containers on the laptop" is
    trivially true there). It is covered by stub tests (compose detection
    with an empty `RUN_CMD`) and by implementer check 7's throwaway compose
    container. The PR says so, so the compose path is not taken as verified
    end to end.

## Validation

Real service, in an isolated scratch app (never the owner's running app), on
this repo's `web/remote` app (Decision 21), with `RUN_CMD` and `APP_PORT` from
implementer check 9, and `sbx` signed in to the owner's account (reached as
found in implementer check 1). This creates small billed sandboxes on the
owner's Docker account; all are removed at the end:

- [ ] The project runs for **two tasks at once** on `sbx` cloud from the
      ready-made pair (`http://localhost:<port>` answers for each),
      and `docker ps` / `sbx ls` on the Mac show no new containers or local
      sandboxes.
- [ ] **Each link opens privately**: `http://localhost:<port>` works on the
      Mac, and no public URL was created (`sbx --cloud port ls <id>` shows
      nothing published).
- [ ] **An expired sandbox shows as Ended**: removing one from outside with
      `sbx --no-input --cloud rm --force <id>` (an attached sandbox does not
      expire on its own) makes its start script report `gone=1` and the task
      show Ended within about a minute.
- [ ] **Archiving both tasks leaves `sbx --cloud ls` empty.**
- [ ] An edit in the worktree reaches the sandbox within a few seconds, and a
      deleted file is deleted there. A git-ignored file is not sent unless it
      is in `SYNC_ALSO`.
- [ ] Redeploy reuses the same sandbox ID and restarts the project without a
      port clash.
- [ ] `kill -9` of only the start script, with `SBX_TTL=3m` and the tunnel
      idle: the SSH master ends and `sbx --cloud ttl --json <id>` says not
      found within the TTL plus 2 minutes of the kill.
- [ ] Stop on a running environment ends with `gone=1` only after `ttl` says
      not found; the environment shows Stopped.
- [ ] `SBX_CLOUD=0` runs the same project in a local `sbx` VM with the link on
      `localhost`, and Stop leaves `sbx ls` empty.
- [ ] `~/.ssh/config` is unchanged by running the scripts.
- [ ] **Secrets**, with a dummy value (`SBX_SECRETS="OO_CHECK_TOKEN=<an
      allowed host that echoes request headers>"`). This repo does not ignore
      `.env`, so the value comes from the environment: exported in the
      scratch app's launch wrapper, which its own tmux server and the start
      runner inherit (if it does not reach the script, set it with
      `tmux set-environment -g` on the scratch server). Inside the sandbox
      `OO_CHECK_TOKEN` is a placeholder and the real value is in no file
      there (`grep -r` of the synced folder); a request to that host shows
      the real value in the echoed header; the Start tab's output and the
      report file never contain the value.
- [ ] **A secret in a non-ignored `.env` is refused**: with
      `OO_CHECK_TOKEN=<dummy>` in the task worktree's `.env` (untracked, not
      committed, deleted after) and the variable not in the environment,
      Start fails with `note=OO_CHECK_TOKEN is in SBX_SECRETS and in synced
      .env; remove one`, and `sbx --cloud ls` shows no new sandbox.
- [ ] **After archiving both tasks, `sbx --cloud secret ls --json` lists no
      secret for either environment**, and the owner's global secrets (if
      any) are unchanged.

Editor:

- [ ] On a project with untouched start and stop scripts, **Use sbx scripts**
      writes both without asking and opens start.sh with the note.
- [ ] With an edited start or stop script, it asks; Cancel writes nothing;
      Replace writes the pair and keeps `.prev` copies that are not listed in
      the TOML.
- [ ] With unsaved edits open in the editor, nothing is written and the note
      says so.
- [ ] The chip is absent on Setup and Teardown, and on legacy projects.
- [ ] After writing over other scripts, the next Start asks for approval
      again; writing the identical pair over an approved copy does not.

Tests and repo rules:

- [ ] Unit tests in `crates/worktrees` for `ready_made`: the untouched rule
      (missing, template, edited, extra listed script), `write_script_pair`
      (fresh, replace with `.prev`, TOML lists exact, mode 755, nothing
      written outside `data_dir`), approval asked again after writing over
      other scripts and kept when the identical pair is written again, and
      each script's line 2 starting with `# Sends`.
- [ ] Unix-only script tests with stub `sbx` (and `ssh`/`rsync` where needed)
      on a temp `PATH`: stop with `rm` then not found reports `gone=1`, exit 0;
      stop with the sandbox still found past a short `OO_SBX_STOP_BUDGET`
      exits non-zero with no `gone=1`; stop with an unreadable state never
      reports `gone=1`; stop with no ID and no sandbox of that name reports
      `gone=1`; start writes `sbx-mode` before `create` and `id=` right after
      it; start reuses an orphan found by name; start reports `gone=1` and
      exits 0 when `ttl` says not found; start exits non-zero with a note and
      no `gone=1` when `ttl` says stopped; start fails with a note before
      creating anything when `APP_PORT` is empty; with `RUN_CMD` empty, start
      runs `docker compose up --build --remove-orphans` in the sandbox when
      the worktree has a compose file, and fails with
      `note=set RUN_CMD in start.sh` before creating anything when it has
      none (the real-service check does not cover compose, Decision 23).
- [ ] Secret stub tests: start stores each `SBX_SECRETS` entry before
      `create`, with `--sandbox <env-name>`, an explicit `--name` and
      `--value-stdin`, sends none to a reused sandbox, and removes them
      when `create` fails or the sandbox is gone (the stub
      records its `argv` and stdin: the value is on stdin only, and appears
      in no `argv`, report line or output); the value is read from the
      environment first, then `.env` (quotes removed); a missing value, a
      wildcard or IP host, a name also defined in a `SYNC_ALSO` file, or a
      name defined in a `.env` git does not ignore (not in `SYNC_ALSO`) fails
      with its note before `create` is called, while the same `.env` when
      git-ignored is read without complaint; `sbx-secrets` holds names and
      hosts and no values; stop calls `secret rm --sandbox <env-name> <name> -f`
      for each line and never without `--sandbox`; a failing `secret rm`
      still lets stop report `gone=1` once the sandbox is not found.
- [ ] `bash -n` passes on both scripts in a test; `shellcheck` is clean when
      run locally.
- [ ] `cargo test` passes in the repo root and, separately, from
      `crates/harness-app` (the root build skips it).
- [ ] No `cargo fmt` in `crates/harness-app`.
- [ ] App text has no em-dashes and no Oxford commas.
- [ ] `CHANGELOG.md` has an Unreleased line under Added.
