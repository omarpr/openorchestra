# Task environments M5: built-in remote machine

Linear OO-5. Milestone 5 of `docs/plans/2026-12-05-task-environments.md`.
Builds on the M1 contract (OO-1, #41; design in
`docs/superpowers/specs/2026-12-05-task-environments-m1-design.md`) and reuses
the sync and tunnel design of the M3 `sbx` scripts (OO-3, #55;
`docs/specs/task-environments-m3-sbx-scripts.md`).

Status: written with the owner's answers of 2026-12-06:

1. **Backend: a remote Docker machine** the user registers in Settings and
   reaches over SSH (not a built-in `sbx`).
2. **Consent: "We need to always ask for approval, user consent is very
   important."** Read here as: every Start that sends code asks (Decision 2).
3. **Lost connection: "Could you verify if it's ended or disconnected?"** Read
   here as: the app tells the two apart, showing a new **Disconnected** state
   while the machine cannot be reached and **Ended** only once it has checked
   that nothing is left (Decision 3). This replaces the ticket's "pulling the
   network cable shows the environment as Ended".

## Problem

Today a project gets an environment only by writing (or adopting) a start and
stop script pair. The owner wants a backend built into the app: a project
with a compose file gets an environment on a machine the user owns, from
Start alone, with no script. The app keeps the worktree in step on the
machine (uncommitted edits included), runs one compose stack per task named
after the environment, and tunnels the stack's port to `HARNESS_ENV_PORT`, so
the link stays private on `localhost`.

The plan's anti-goal still holds: no environment may be running without the
app knowing. So the built-in backend rides on the M1 record, states, actions,
stop copy and Start tab rather than adding a second lifecycle. The pitch's
promise that code leaves the Mac only with the user's approval also holds:
the built-in backend asks every time (Decision 2).

## Behavior

### Settings: the machine

A new Settings section **Environments**, between Factory and Notifications.
(The existing **Remote** section is the LAN remote control and is not
touched.) It holds one machine:

```
Environments

Run a task's environment on a machine you own. openOrchestra sends the
project there over SSH and runs its compose file. You are asked before
anything is sent.

Name            [build-box              ]
SSH host        [build-box.local        ]   a host name or a Host from ~/.ssh/config
User            [omar                   ]   optional
Port            [                       ]   optional
Key file        [~/.ssh/id_ed25519      ]   optional
Folder          [openorchestra          ]   on the machine, under your home

[Save]  [Test connection]  [Remove machine]
Connected. Docker Compose 2.29.1, rsync 3.2.7
```

- **Name** defaults to the host when empty. It is what the app shows ("on
  build-box").
- **SSH host** is required. Everything else is optional; empty fields fall
  back to the user's `~/.ssh/config` and ssh's defaults. **Folder** defaults
  to `openorchestra` (relative to the remote home; an absolute path is used
  as is).
- **Save** writes `<data_dir>/environments/machine.json` (see Approach). A
  host with characters outside `[A-Za-z0-9._@:-]`, a port outside 1 to
  65535, or a folder with characters the shipped scripts refuse (anything
  but `[A-Za-z0-9._/-]`, a leading `-`; a leading `~` or `~/` means the
  home) is refused with a note under the field.
- **Test connection** runs off the UI thread with the same SSH options the
  environment uses (Approach, "SSH"). It checks, in order: SSH connects (key
  or agent only, never a password prompt); `bash`, `rsync` and
  `docker compose version` work without `sudo`; Compose is 2.24.4 or later.
  The result is one line under the buttons: "Connected. Docker Compose
  <v>, rsync <v>" or the first failing check ("ssh: Permission denied
  (publickey)", "docker compose not found on build-box", "Docker Compose
  2.20.2 is too old: 2.24.4 or later is needed", "rsync not found on
  build-box: install it there"). The first successful connection to a host
  records its host key (Approach, "Host keys").
- **Remove machine** asks "Remove build-box? Environments open on it keep
  running until you stop them." (**Cancel**, **Remove**). Open environments
  keep the machine they started on (they carry a copy of its settings), so
  Stop, Redeploy and archive still reach it.
- Editing and saving the machine never changes an open environment. A
  changed machine applies to the next Start of an environment that is not
  open.
- On Windows the section says "Environments need macOS or Linux" and its
  fields are disabled (M1's rule: no tmux on Windows).

### Which projects use it

For each member repo of the selected task, in this order:

1. The project has start scripts (the hooks TOML's start phase is not
   empty): **scripts**, exactly as M1. The built-in backend is not offered,
   whatever else the project has.
2. No start scripts, the member's worktree has a compose file at its root
   (`compose.yaml`, `compose.yml`, `docker-compose.yaml`,
   `docker-compose.yml`, first found), and a machine is saved: **built-in**.
3. Otherwise: no environment, as today.

An **open** record keeps the backend it was started with, whatever the
project has now. A built-in record is one whose saved `env` holds
`OO_REMOTE_HOST` (Approach). So adding start scripts while a built-in
environment is Left running does not strand its stack: its Start, Stop and
Redeploy stay built-in until the record closes.

### Environment tool tab

- A built-in member gets a row like a scripts member. The row's state line
  adds "on <machine name>": `web  ○ Stopped  on build-box`.
- The "No start script: <repo>, …" line lists only members that have neither
  scripts nor the built-in backend. A member left out only because no machine
  is saved gets its own line instead: "web has a compose file. Add a
  machine in Settings to run it there." with a button **Add a machine** that
  opens Settings on Environments.
- Rows of built-in environments show the states and buttons below. Show
  output, Open and Copy link work as in M1.

### Asking before anything is sent

Every **Start** of a built-in environment opens a confirmation before any
record is written or anything runs:

```
Send web to build-box?

openOrchestra copies the web worktree of task "Fix login" to
omar@build-box.local, folder openorchestra/oo-fix-login-web, and runs its
compose.yaml there.

Sent: every file git does not ignore. Your edits keep being sent while the
environment runs.
Not sent: files git ignores (such as .env), .git and .harness.
compose.yaml reads .env, which git ignores, so it is not sent.

The link stays on this Mac at localhost:41207. Stop removes the stack, its
volumes and the copy on build-box.

                                   [Don't start]  [Send and start]
```

- The user, host, port (when not 22) and folder are the ones this Start will
  use: Settings' machine for a closed record, the record's own copy for an
  open one (Failed, Left running).
- The warning line appears for each `env_file` path in the compose files
  that git ignores or that is missing ("…, which is missing, so …"), and
  for a root `.env` that git ignores. A missing root `.env` is warned about
  only when a compose file uses a variable, since compose reads it only to
  fill variables (amended while building). It is advice; Start is still
  allowed.
- **Send and start** starts with exactly the machine, folder and compose
  analysis the dialog showed (they are captured when the dialog opens and
  handed to Start, not read again). **Don't start**, Escape or closing the
  dialog starts nothing, with the note "start skipped: not sent to
  build-box".
- One dialog per environment. A second Start pressed while one is open
  focuses it.

What asks and what does not:

| Path | Asks? |
| --- | --- |
| Start from Stopped, Ended, Failed or Left running | Yes, every time. Approval is never remembered. |
| Redeploy (Starting, Running, Disconnected) | No. It continues the run the user approved, on the record's own machine and folder. |
| The start script reconnecting and resending after a drop | No. Same run. |
| App relaunch picking up a running start script | No. Nothing new is started. |
| Start with the task (auto-start) | Never auto-starts a built-in project: the switch applies to scripts only (M1's collector already requires a start script). The chip's tooltip says so when the project has no start scripts. |
| Stop, archive, remove | No. They only remove things. |
| Retry in "Left running from removed tasks" | No. It runs the stop copy. |

### States

The M1 table gains one state. Rows not shown are unchanged and apply to
built-in environments as to scripts.

| State | When | Mark | Actions |
| --- | --- | --- | --- |
| Disconnected | Start script running, and its last report says `disconnected=1`. | Amber | Redeploy, Stop, Show output |

- **Precedence** in `state()`: Stopping first (as today); then, while the
  runner is alive or launching, Disconnected when `disconnected=1`, else
  Running or Starting as today. `disconnected=1` with the runner dead counts
  for nothing: the M1 rules for a dead runner apply (normally Left running,
  as an `id` was reported).
- The row shows no link while Disconnected, and the note the script
  reported ("lost the connection to build-box; retrying (attempt 4)"). The
  rail tooltip counts it: "Environment · 1 disconnected". The sidebar dot is
  amber.
- `disconnected=` is a new key of the general report contract, usable by any
  start script. A Redeploy drops it like every key but `id` (M1's
  `carry_over`).

### Losing the connection (the cable test)

What the user sees when the Mac loses the machine (cable pulled, Wi-Fi off,
laptop asleep, the machine down):

1. Within about 20 s the row turns **Disconnected**, "lost the connection to
   build-box; retrying". The link is hidden. The start script keeps retrying
   with backoff (2 s doubling to 30 s) for as long as it runs. It never gives
   up on its own.
2. When the machine answers again, the script **checks** before it shows
   anything else:
   - **The stack is running** (the linked service's container runs): it
     re-opens the tunnel, resends the worktree, follows the logs again and
     reports `disconnected=0`. The row is **Running** again with the same
     link. Nothing was restarted.
   - **The stack is there but stopped** (containers exist, the linked one
     not running, for example the machine rebooted): it reports
     `disconnected=0` and the note "the stack stopped on build-box while
     disconnected", and exits non-zero. The row is **Left running** (its `id`
     is reported). **Start** asks, then brings it up again in place (same
     project, same volumes). **Stop** removes it.
   - **Nothing is left** (no containers, no volumes, no network of the
     compose project, and no copy folder): it reports `gone=1` and exits 0.
     The row is **Ended**. **Start** asks, then makes a new stack.
   - **The compose project is gone but leftovers remain** (volumes, the
     copy folder): the script removes them, exactly as Stop would, then
     checks again. Only when the check shows nothing left does it report
     `gone=1`. If any removal fails, it exits non-zero instead (Left
     running, with the error), never Ended.
3. If the start script itself dies while disconnected (tmux server killed,
   the Mac reboots), M1 applies: **Left running**. **Start** asks, then the
   script connects (or shows Disconnected and keeps trying), sends the
   worktree and runs `up` on whatever is there: a stopped stack comes up in
   place (same project, same volumes), a removed one is made again. Step 2's
   check is only for a script that survives the drop.

So "Start recovers it" holds for every outcome a cable pull can leave:
Running needs nothing, Left running and Ended recover with Start.

A host key that no longer matches is not a dropped connection: the script
exits non-zero with ssh's message ("host key for build-box.local has
changed") and the row is Left running.

### Stop, archive and remove

- **Stop** runs the record's stop copy (the shipped stop script, with the
  record's machine). It removes the compose project with its volumes and the
  images it built, then the copy folder and the script's state folder on the
  machine, then checks the project is gone. On success the record closes
  (Stopped), as M1.
- **Machine unreachable**: stop tries to connect three times (10 s timeout
  each, 5 s apart), well inside M1's 120 s stop limit, then fails with
  "could not reach build-box: <ssh's message>". M1 applies: the record stays
  open and shows Left running with that output.
- **Archive and remove** run the same stop first, as M1. A failed stop puts
  the environment in "Left running from removed tasks" with **Retry**, and the
  end note says "environment <name> left running".
- **Stop while Disconnected** therefore usually ends Left running, which is
  honest: the stack may still be on the machine. Retry or Stop again once it
  is reachable.

### What runs on the machine

- One folder per environment: `<folder>/<env-name>/` holds the copy of the
  worktree; `<folder>/<env-name>.oo/` holds the script's own files (the
  compose override, logs, the run's status). Two tasks never share either.
- The compose project name is `HARNESS_ENV_NAME`
  (`oo-<task-slug>-<repo>`, already lowercase and `[a-z0-9-]`), so each task
  has its own containers, networks and volumes.
- **Nothing is published on the machine's network.** Every service's
  published ports are removed, and the linked service gets one port bound to
  the machine's `127.0.0.1` on a port Docker picks. The tunnel forwards
  `localhost:$HARNESS_ENV_PORT` on the Mac to that port over SSH. So fixed
  host ports in the compose file (`"3000:3000"`) neither clash between tasks
  nor open the project to the machine's network.
- **Which service the link goes to**:
  - the service with the label `openorchestra.port` (its value is the
    container port, for example `openorchestra.port: "3000"`); more than one
    such service is an error;
  - else the only service that publishes ports, at its first port's
    container port;
  - else Start fails before asking, with a note: "web: no service in
    compose.yaml publishes a port. Add the label openorchestra.port to the one
    to link." or "web: several services publish ports (api, web). Add the
    label openorchestra.port to the one to link."
- A service with `network_mode: host` fails Start before asking: "web:
  service <s> uses the host network, which would expose it on build-box".
  So does a `network_mode` that uses a variable (`${MODE:-host}`), whatever
  its default, since compose fills it in on the machine: "web: service <s>
  takes its network_mode from a variable, which could put it on the host
  network of build-box. Write the mode out".
- The script first builds and creates the stack without starting it
  (`create --build --remove-orphans`), then lists every container's
  published ports and network as compose resolved them on the machine (so
  `include:` files and the machine's variables count). A port not bound to
  `127.0.0.1` fails: "service <s> publishes port <n> on build-box's
  network. openOrchestra keeps environments private: remove that port." So
  does a container on the host network: "service <s> uses the host
  network, which would expose it on build-box. openOrchestra keeps
  environments private: remove network_mode: host." The created stack is
  taken down, the row is Left running and Stop removes it. The same check
  runs again after `up` (amended while building: it first ran only after
  `up`, when such a port could already listen).
- The stack runs **detached** (`up -d --remove-orphans`), so a
  dropped connection does not stop it. The Start tab shows
  `docker compose logs -f` for the project while connected.
- A crash of the linked service while connected ends the script with
  "the linked service <s> stopped (status N)", as M3's "the project exited":
  Left running, Start brings it up again, Stop removes it.

### Staleness

The start script reports `stale=1` when an edit has waited more than 5 s to
be sent, and `stale=0` once a sync that started after it succeeded (M3's
rule). While Disconnected, edits pile up and the row shows "stale" too; the
first sync after reconnecting clears it. Compose does not rebuild on its own
when files change: a project that needs a rebuild uses Redeploy (or its own
file watcher inside the container).

### Edge cases

- **No machine saved** while a built-in environment is open: it keeps
  working from its own copy of the machine; Start of that open record still
  asks and uses that copy.
- **Machine settings changed** while an environment is open: as above. The
  dialog shows the record's machine, not Settings'.
- **The compose file is removed** from the worktree while the environment is
  open: the running stack is untouched. Redeploy fails ("web: no compose
  file") and leaves the record as it was; Stop works.
- **The project gains start scripts** while a built-in record is open: the
  record stays built-in until it closes (see "Which projects use it").
- **Two tasks on one machine**: independent projects, folders and ports.
- **The Mac sleeps**: the start script pauses with it. On wake, the SSH
  connection is found dead within about 20 s, the row is Disconnected, and
  the reconnect check runs. This is the common case of a lost connection.
- **App quits**: as M1, nothing stops. Relaunch picks up the running start
  script; its report says Running or Disconnected.
- **Windows**: no built-in backend (M1's rule).
- **An older app build** sharing `~/.openorchestra`: it has no Environments
  section and no built-in backend. It can still Stop a built-in environment,
  because the record's stop copy and saved `env` carry everything stop
  needs. It shows Disconnected as Running or Starting (it does not know the
  key). Accepted.

## Approach

The built-in backend is an **app-shipped start and stop script pair** run
through M1's Start path. It is not a second, in-process lifecycle. The app
chooses the pair and the machine, asks, and writes the values the pair
needs; from there M1 does everything: the record, the gate, the Start tab,
the stop copy, relaunch pickup, archive. This keeps M1's rule that the
environment is running exactly while its start script runs in its tab, and
reuses M3's sync and reconnect code, which ran against a real cloud
sandbox.

### `crates/task-env`

- `src/builtin/remote-start.sh`, `src/builtin/remote-stop.sh` (new): bash,
  built from `crates/worktrees/src/ready_made/sbx-start.sh` and
  `sbx-stop.sh`, keeping: the SSH ControlMaster that carries the tunnel and
  every command, `make_lists` / `rsync_now` / `sync_loop` (what is sent,
  mirrored deletions, `stale`), `connect` with backoff, `end_sync`, the
  watchdog, `cleanup` on HUP. Dropping: everything `sbx` (create, TTL,
  secrets, local mode, `expires`). Adding:
  - reads `OO_REMOTE_*` (below) instead of a settings block; fails with a
    clear message when one is missing;
  - first run: `mkdir -p` the two folders, send the override
    (`$HARNESS_ENV_DIR/compose.override.yaml`) to `<env-name>.oo/`, sync,
    then `docker compose -p "$HARNESS_ENV_NAME" -f <each compose file> -f
    <override> create --build --remove-orphans`, the check above, then
    `up -d --remove-orphans`;
  - reports `id=<env-name>@<host>` before the first `up`, so anything made
    from then on shows as Left running if start dies;
  - the publisher check after `up` (Go template
    `{{.Service}}{{range .Publishers}} {{.URL}}:{{.PublishedPort}}->{{.TargetPort}}{{end}}`,
    checked here against Compose v5.5.0);
  - `docker compose -p NAME port <service> <target>` gives
    `127.0.0.1:<n>`; the tunnel is added to the running master with
    `ssh -O forward -L $HARNESS_ENV_PORT:127.0.0.1:<n>` (and cancelled and
    re-added when `<n>` changes after a reconnect or a re-up);
  - `docker compose -p NAME logs -f --no-color` followed in the tab;
  - on a dropped master: `report disconnected=1` plus the note, reconnect
    loop, then the check of "Losing the connection" step 2, which uses
    `docker compose ls -a --filter name=^NAME$`, `ps -a`, `docker volume ls
    -q --filter label=com.docker.compose.project=NAME`, `docker network ls`
    with the same label, and `test -d` on the folders. `gone=1` only from a
    check that ran and saw nothing; an ssh or docker failure during the
    check is "cannot tell" and keeps it Disconnected (still retrying);
  - a host-key failure (`Host key verification failed`) exits non-zero.
  Stop: connect with the three tries, `docker compose -p NAME down -v
  --rmi local --remove-orphans` (with the override and compose files when the
  folder is there; by project name otherwise), `rm -rf` both folders, then
  the same check; exit 0 only when it shows nothing left.
- `src/builtin.rs` (new): `REMOTE_START: &str` and `REMOTE_STOP: &str`
  (`include_str!`), returned as M1 `Script`s (`remote-start.sh`,
  `remote-stop.sh`), and `remote_env(machine: &Machine, plan: &ComposePlan,
  data_dir) -> Vec<(String, String)>` giving the `OO_REMOTE_*` values:
  `OO_REMOTE_NAME`, `OO_REMOTE_HOST`, `OO_REMOTE_USER`, `OO_REMOTE_PORT`,
  `OO_REMOTE_KEY`, `OO_REMOTE_FOLDER`, `OO_REMOTE_KNOWN_HOSTS`,
  `OO_REMOTE_COMPOSE_FILES` (newline-separated, relative to the worktree),
  `OO_REMOTE_SERVICE`, `OO_REMOTE_TARGET_PORT`. These go into the record's
  `env` with the `HARNESS_*` values, so the stop copy, a relaunch and an
  older build all have them.
- `src/machine.rs` (new): `Machine { name, host, user, port, key, folder }`
  with validation (the Settings rules), load and save of
  `<data_dir>/environments/machine.json` under the environments lock,
  atomic write; an unreadable file is an error, never written over. Its own
  file, not `settings.json` (`EnvSettings::set_saved` re-serializes its own
  struct, so an older build would drop a new field) and not `prefs.json`
  (the same problem). `Machine::ssh_args(data_dir)` builds the shared ssh
  options (below) for Test connection; the scripts build the same list from
  `OO_REMOTE_*`, and a test keeps the two in step.
- `src/compose.rs` (new; adds `serde_yaml_ng = "0.10"`, already used by
  `crates/factory`): `plan(worktree) -> Result<ComposePlan, String>`. It reads
  the compose file found by the rule above, plus a `compose.override.yaml` /
  `docker-compose.override.yml` beside it when present (compose's own
  default pair; listed in `files` in that order). It returns `files`, the
  linked `service` and `target` port, the override YAML text, and the
  `warnings` for the dialog. It handles short port syntax (`"3000"`,
  `"3000:3000"`, `"127.0.0.1:3000:3000"`, `"3000/tcp"`, ranges: first
  port), long syntax (`target:`), labels as a map or a list, and
  `${VAR:-default}` / `${VAR-default}` in a port (the default is used;
  any other interpolation in the linked port is an error naming it). When
  the root `.env` is sent (git does not ignore it), compose on the machine
  reads it, so a variable it sets fills the port as compose would:
  `${VAR:-d}` takes `d` for an empty value, `${VAR-d}` does not, and
  `${VAR}` needs no default (amended while building).
  `include:` and `extends:` are not followed (the before-`up` check is the
  safety net). The override sets `ports: !reset []` on every service that
  has ports and `ports: !override ["127.0.0.1::<target>"]` on the linked
  one. `!reset` / `!override` are Compose 2.24.4+; checked here against
  Compose v5.5.0 (two projects from one file ran side by side on
  `127.0.0.1:32768` and `:32769`; `down -v` left nothing listed). Every
  rule above is a unit test.
- `src/report.rs`: `Report` gains `disconnected: bool` (true only for `1`;
  last key wins).
- `src/state.rs`: `EnvState::Disconnected` ("Disconnected"), the precedence
  above, `mark` → Amber. Tests: each new row, `disconnected=1` with a dead
  runner (Left running), with Stopping (Stopping).
- `src/files.rs`: write `compose.override.yaml` into `state/`
  (`HARNESS_ENV_DIR`) at launch, atomically.
- `src/lib.rs`: export the new modules.

### SSH

All of Test connection, start and stop use one option set, on top of the
user's own `~/.ssh/config` (so a `Host` alias, `ProxyJump` and the like
work):

`-o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5
-o ServerAliveCountMax=3 -o StrictHostKeyChecking=accept-new
-o UserKnownHostsFile="<data_dir>/environments/known_hosts ~/.ssh/known_hosts"`,
plus `-p <port>`, `-l <user>`, and `-i <key> -o IdentitiesOnly=yes` when
those are set. The scripts write this into a small `ssh` wrapper in their
control folder (a short `/tmp/oo-remote.XXXXXX` path for the control socket,
as M3) and pass it to `rsync -e`. The control master and the tunnel are as
in M3.

### Host keys

A host already in the user's `~/.ssh/known_hosts` is checked against it. A
new host's key is recorded the first time it connects (Test connection or the
first Start) in `<data_dir>/environments/known_hosts`, and checked against
that after. A changed key fails with ssh's message and is never replaced by
the app; Settings' test line says how to fix it ("the host key of
build-box.local changed. If that is expected, remove its line from
<path>").

### `crates/harness-app`

- `src/workspace/environments.rs`:
  - `env_start`: before `load_trusted_bytes`, decide the backend. An open
    record with `OO_REMOTE_HOST` in its `env`, or a project matching rule 2 of
    "Which projects use it", is built-in. For built-in on a non-redeploy
    Start: run `compose::plan` (an error is the note and nothing else), build
    the consent prompt from the record's machine (open) or Settings' (closed),
    and return. On approval, `env_start_builtin(task_id, repo, machine,
    plan, redeploy)` does what `env_start` does after the approval check,
    with `start` = `[REMOTE_START]`, `stop` = `[REMOTE_STOP]`,
    `has_stop_copy = true`, `env` extended with `remote_env`, and the
    override written to `state/`. Redeploy of a built-in record skips the
    prompt and reuses the record's `OO_REMOTE_*` values (machine and
    folder), re-planning the compose file. The existing "has no start
    script" error stays for the scripts path only.
  - The member rule that decides rows, the "No start script" line
    (`no_start_line`) and the new "Add a machine" line.
  - `rail_tip` gains the disconnected count.
  - Test connection job: runs `ssh <args> bash -s` with the checks script
    off the UI thread and stores the line for Settings.
- `src/workspace.rs`: `EnvConsentPrompt { task_id, repo, machine,
  plan, port, env_name }` beside `HookTrustPrompt`; `SettingsSection::Environments`
  (label "Environments") in `ALL` after Factory.
- `src/workspace/ui/dialogs.rs`: renders the consent dialog (text above;
  **Don't start** / **Send and start**; Escape is Don't start).
- `src/workspace/ui/settings_environments.rs` (new; `settings.rs` is
  already 2000 lines): the section above. Registered where `settings.rs`
  dispatches sections.
- `src/workspace/ui/environment_panel.rs`: "on <machine>" on built-in rows;
  Disconnected rows (no link, note, buttons); the Add a machine line and
  button.
- `src/workspace/ui/center.rs`: the Start with the task chip's tooltip adds
  "Projects without start scripts do not start with the task" when the
  project has none.
- `src/workspace/ui/sidebar.rs`, `ui/rail.rs`: nothing beyond the new mark
  (they already go through `mark` / `worst`).

### Docs

- `docs/plans/2026-12-05-task-environments.md`: milestone 5 says built (when
  it is), the open question "Which built-in backend" is answered (remote
  machine, 2026-12-06), the Constraints quote of the pitch gains the
  built-in backend: "… the start script you approved for it, or the built-in
  remote machine after you confirm each Start, sends a copy of the code to
  the machine you chose." The "Done when" of milestone 5 is reworded as in
  Validation.
- `CHANGELOG.md`, Unreleased, Added: one line, for example "Run a task's
  environment on your own machine with no scripts: add it in Settings >
  Environments, and a project with a compose file gets a Start button that
  sends the worktree there over SSH after you confirm."

## Decisions

1. **Remote Docker machine, not built-in `sbx`.** Owner's answer.
2. **Consent asks on every Start (assumption from "always ask").** Not
   remembered per project or machine. Redeploy, reconnects and relaunch do
   not ask, because they continue a run the user approved on the same
   machine and folder. The other reading, asking once per project and
   machine like script approval, is in Open questions.
3. **Disconnected is a new state (assumption from "verify if it's ended or
   disconnected").** Ended is shown only after a check found nothing left,
   which keeps M1's meaning of Ended (`gone=1`, nothing left, Stop never
   runs). The ticket's "shows Ended" is replaced.
4. **Built-in = an app-shipped script pair run by M1**, not in-process Rust.
   It keeps the Start tab, the running rule, relaunch and the stop copy, and
   reuses M3's tested sync code. Cost: shell code, tested with stubs.
5. **Scripts win.** A project with start scripts never uses the built-in
   backend. An open record keeps its backend until it closes.
6. **One machine** in Settings for M5. Several machines and a per-project
   choice are later.
7. **Machine settings live in `environments/machine.json`**, not
   `settings.json` or `prefs.json` (older builds would drop the field).
8. **Open records carry their machine** in `env` (`OO_REMOTE_*`), so
   Settings changes never redirect an open environment, and an older build
   can still stop it.
9. **No ports on the machine's network.** All published ports are reset;
   the linked service gets an ephemeral port on the machine's `127.0.0.1`,
   reached through the SSH tunnel. The app parses the compose file to build
   the override; a check of the created stack before `up` catches what it
   could not see.
10. **Link choice**: the `openorchestra.port` label, else the only service
    with ports. No Settings field per project. (Assumption.)
11. **What is sent** is M3's rule: files git does not ignore, minus `.git`
    and `.harness`; deletions mirrored only for files sent before. Git-ignored
    files such as `.env` are not sent; the dialog warns when the compose file
    reads one. No "also send" list in M5. (Assumption; see Open questions.)
12. **Stop removes everything**: containers, networks, volumes, locally built
    images (`--rmi local`), the copy and the state folder. (Assumption.)
13. **The stack runs detached** so a dropped connection does not stop it,
    and the reconnect check can find it running.
14. **Host keys: trust on first use**, recorded in the app's own
    `known_hosts`, alongside the user's own. A changed key is never
    accepted. (Assumption.)
15. **No auto-start** for built-in projects. Start with the task still needs
    a start script. (Assumption, from Decision 2.)
16. **Disconnected is amber**, the link is hidden, and the buttons are
    Redeploy, Stop and Show output. (Assumption.)
17. **Remote requirements**: bash, rsync, Docker with Compose 2.24.4+, usable
    without `sudo`. Linux or macOS Docker hosts both work, since the tunnel
    targets the machine's loopback, not container IPs. The script does not
    install anything there.
18. **Settings section named Environments**, separate from the existing
    Remote (LAN remote control).

## Validation

Automated (`cargo test` at the root and, separately, in
`crates/harness-app`; no `cargo fmt` in harness-app; clippy as CI runs it):

- [x] `task-env` `compose.rs`: every rule of "Which service the link goes
      to", the port syntaxes, labels as map and list, `${VAR:-d}`, the
      override text (`!reset` on every service with ports, `!override` with
      `127.0.0.1::<target>` on the linked one), `network_mode: host`
      refused, the `.env` and `env_file` warnings.
- [x] `task-env` `state.rs`: Disconnected precedence (runner alive or
      launching), `disconnected=1` with a dead runner is Left running,
      Stopping wins, the mark is Amber; `report.rs` parses `disconnected`.
- [x] `task-env` `machine.rs`: validation, save and load under the lock, an
      unreadable file is not overwritten, `ssh_args` matches the scripts'
      option list.
- [x] Script tests in the style of `crates/worktrees/tests/sbx_scripts.rs`
      (stub `ssh` that runs the remote side locally with `HOME` set to a
      folder, real `rsync` when present, stub `docker` recording calls and
      holding project state), covering: first start sends the files and runs
      `up -d` with the project name and both `-f` files; `id=` before `up`;
      the tunnel forward to the `port` answer; an edit is sent and `stale`
      goes 1 then 0; a git-ignored file is never sent; a dropped master
      reports `disconnected=1` then, on reconnect, each outcome of step 2
      (running → `disconnected=0` and still running; stopped → non-zero exit
      with the note; nothing left → `gone=1` exit 0; leftovers → removed then
      `gone=1`; a failed removal → non-zero, no `gone`); a check that cannot
      run never reports `gone`; a publisher off `127.0.0.1` fails the start
      and brings the stack down; stop removes and checks, fails without
      `gone` when the machine is unreachable and finishes within 60 s; a
      host-key failure exits non-zero; HUP leaves the stack running.
- [ ] App unit tests: backend choice per member (scripts win; compose plus
      machine; open built-in record stays built-in), the consent prompt is
      raised on Start and not on Redeploy, approval hands the captured
      machine to the launch (a Settings change between prompt and approval
      does not change it), the row and line texts, `rail_tip` with
      disconnected. (All covered except the captured-machine handoff,
      which `env_consent_send` does by passing the prompt's own machine and
      plan; no test drives it through gpui yet.)

In a scratch app (isolated `HOME` and tmux, per the repo's visual-check
practice; never the user's running app), with a **real machine** (SSH host
with Docker and Compose 2.24.4+; see Open questions):

- [ ] Settings > Environments: save, Test connection succeeds and shows the
      versions; a wrong host and a missing compose plugin each show the
      right line.
- [ ] A task on a project with `compose.yaml` and no scripts shows a row
      "on <machine>". Start shows the dialog with the right host, folder and
      warnings. Don't start sends nothing (nothing on the machine). Send and
      start: Running, the link opens the app through `localhost`, nothing of
      the project listens on the machine's public interface (`ss -ltn` on
      the machine shows only `127.0.0.1` ports for it).
- [ ] An uncommitted edit in the worktree reaches the machine within a few
      seconds; a deleted file is deleted there.
- [ ] **Cable test (reworded done-criterion)**: with the environment
      Running, cut the Mac's network. The row shows Disconnected within
      about 20 s. Restore it: the row is Running again with the same link and
      the stack was not restarted. Repeat with the stack removed on the
      machine while the Mac is off the network (`docker compose -p <name>
      down -v` there): on reconnect the row is Ended; Start (after the
      dialog) brings up a new stack. Repeat with the stack only stopped:
      Left running; Start recovers it in place.
- [ ] Sleep the Mac for a few minutes with an environment Running: on wake
      it goes Disconnected briefly, then Running.
- [ ] Two tasks of the same project, both started on the machine at once:
      both Running, different links, no port clash, each Stop removes only
      its own stack.
- [ ] Stop removes the containers, volumes, networks, built images and both
      folders (`docker compose ls -a`, `docker volume ls`, `ls <folder>` on
      the machine show nothing of it). Before Stop, note the image the
      environment built (`docker image ls '<name>-*'` on the machine); after
      Stop, the same command shows it gone. Stop with the Mac off the network
      ends Left running with "could not reach <machine>"; Retry after
      reconnecting closes it.
- [ ] Archive a task with a Running built-in environment: the stack is
      removed before the worktree is.
- [ ] Quit and relaunch the app while Running and while Disconnected: the
      row comes back in the same state without asking.
- [ ] A project with start scripts and a compose file still uses its
      scripts, with no dialog other than script approval.
- [x] CHANGELOG line and plan-doc wording updated. App text follows the
      style rules (no em-dashes, no Oxford commas).

## Amendments while building

- **A Start brings the stack up in place.** It never ends with the
  reconnect check's outcomes: it syncs and runs `up` on whatever is there
  (same project, same volumes). When its first connection fails and the
  record carries an `id` from before, it shows Disconnected and retries
  with the same backoff; without one it fails after three tries (Failed).
  The check of "Losing the connection" step 2 runs after a drop during a
  run.
- **Remote PATH.** Every command the scripts and Test connection run on the
  machine starts with `PATH="$PATH:/usr/local/bin:/opt/homebrew/bin"`, so
  Docker Desktop and Homebrew tools are found on a macOS Docker host.
- **The tunnel binds `localhost:`** (`-L localhost:$HARNESS_ENV_PORT:…`), so
  the link stays on this Mac even with `GatewayPorts yes` in the user's ssh
  config.
- **Start checks the Compose version** (2.24.4 or later) before `up`, with
  Settings' wording, and a failed `up` still runs the publisher check and
  takes the stack down when a port is open on the machine's network.
- **Start checks the machine before making anything there.** rsync and
  the Compose version are checked read-only before the record gets its
  `id` and before the folders are made, so a machine that cannot run the
  stack ends Failed with nothing on it, not Left running.
- **Git-ignored compose files.** A compose file git ignores is not sent, so
  the row's Start fails before asking, with a note. An override file git
  ignores is left out of the `-f` list and the dialog warns that the stack
  runs without it.
- The root `.env` warning and the folder rule above were amended to match
  the code.

## Open questions

- **Consent frequency.** Assumed: every Start asks. Alternative: ask once
  per project and machine, and again when either changes, like script
  approval. Recommendation: keep every Start, per the owner's "always".
- **Disconnected reading.** Assumed: a new Disconnected state, with Ended
  only after a check finds nothing left. Alternative: show Ended at once on
  a lost connection, as the ticket first said. Recommendation: Disconnected,
  because Ended would close the record and the stack could run on unseen.
- **Files git ignores** (`.env`). Assumed: never sent, with a warning in the
  dialog. Alternative: a per-project "also send" list in Settings, shown in
  the dialog. Recommendation: ship without it, add it if real projects need
  it.
- **A machine to test against.** Needed for the real-machine Validation; the
  automated part does not need it.
