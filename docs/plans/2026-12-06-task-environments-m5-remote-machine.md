# Plan: Task environments M5, built-in remote machine (OO-5)

Spec: [docs/specs/task-environments-m5-remote-machine.md](../specs/task-environments-m5-remote-machine.md).

Seven pull requests, in build order. Each one builds only on the ones
before it and leaves the code building, tested and working on its own.

1. Disconnected state and the `disconnected=` report key (all start scripts).
2. The machine and the compose plan (`task-env`, pure Rust).
3. The shipped stop script, the `OO_REMOTE_*` values and the script test harness.
4. The shipped start script: first start, sync, tunnel, logs.
5. The shipped start script: losing the connection and the reconnect check.
6. Settings > Environments.
7. The built-in backend in the Environment tab: backend choice, consent, Start and Redeploy.

Items 2 to 5 ship code nothing calls yet, and change nothing a user sees.
Item 6 adds a Settings section that only item 7 puts to use. Item 7 turns
the feature on.

## Notes for the implementer

- **House rules.** Follow `CLAUDE.md` and the project memory:
  - run `cargo test` at the root **and**, separately, in
    `crates/harness-app` (root cargo skips it, a false green);
  - no `cargo fmt` in `harness-app`;
  - a CHANGELOG Unreleased line per user-visible PR (items 1, 6 and 7;
    item 7 rewrites item 6's line into the spec's one line);
  - app text has no em-dashes and no Oxford commas; list dialogs say Close;
  - visual checks only in an isolated scratch app (own `HOME`, short
    `TMUX_TMPDIR`, `TMUX` unset), never the user's running app.
- **Windows.** `task-env` is checked for Windows in CI (cross-clippy from
  the Mac is possible). The new script tests are `#![cfg(unix)]`, as
  `crates/worktrees/tests/sbx_scripts.rs` is. `machine.rs` and `compose.rs`
  must build on Windows; only the app hides the feature there.
- **The script test harness.** `sbx_scripts.rs` lives in `crates/worktrees`
  and cannot be imported from `crates/task-env`. Item 3 copies and adapts
  its stub approach (stub `ssh` running the remote side locally with
  `HOME` set to a folder, real `rsync` when present, stub `docker`
  recording calls and holding project state) into
  `crates/task-env/tests/remote_scripts.rs`. Items 4 and 5 add to it.
- **Shared shell code.** The two scripts are separate files. Code both
  need (the SSH option list, the "is anything left" check, the leftover
  removal) is copied, and a test pins that the copies match, as
  `start_and_stop_share_the_lock_code` does for the sbx pair.
- **Script sources.** Start from `crates/worktrees/src/ready_made/sbx-start.sh`
  and `sbx-stop.sh`: keep the ControlMaster, `make_lists` / `rsync_now` /
  `sync_loop`, `connect` with backoff, `end_sync`, the watchdog and
  `cleanup` on HUP; drop everything `sbx` (create, TTL, secrets, local
  mode, `expires`).
- **Member rule needs per-member data.** Today `run_poll` fills
  `Envs::has_start` per repo from the repo root. Rule 2 of "Which projects
  use it" is per member worktree (a compose file at its root) plus a saved
  machine. Item 7 makes the poll also collect, per member worktree, whether
  a compose file is there, and load the machine.
- **Entry points in item 7.** `env_start` is the single entry: Start,
  `env_redeploy`, `env_start_approved` and `env_autostart` all reach it.
  The built-in branch goes before `HooksConfig::load_trusted_bytes`.
  `env_autostart_members` already requires a start script, so built-in
  projects never auto-start; `env_start` with `auto` on a built-in member
  still refuses, as a second guard.
- **Real machine.** The scratch-app Validation of items 6 and 7 needs the
  owner's SSH host with Docker and Compose 2.24.4+. The owner will provide
  one before that Validation. The automated part needs none.
- **Line numbers** in the spec may drift. This plan names functions.

## Items

### 1. Disconnected state and the `disconnected=` report key

**Goal.** Any start script can report `disconnected=1`. While its runner
is alive (or launching), the row shows a new **Disconnected** state: amber,
no link, the reported note, and the buttons Redeploy, Stop and Show output.
The rail tooltip counts it. This is general M1 contract work that the
built-in start script (item 5) uses.

**Changes**

- `crates/task-env/src/report.rs`: `Report.disconnected: bool`, true only
  for `1`, last key wins. `carry_over` already keeps only `id`; add a test
  that it drops `disconnected`.
- `crates/task-env/src/state.rs`: `EnvState::Disconnected`
  ("Disconnected"). Precedence: Stopping first; then, with the runner alive
  or launching, Disconnected when `disconnected=1`, else Running or
  Starting as today. With the runner dead it counts for nothing (M1 rules).
  `mark` gives Amber.
- `crates/harness-app/src/workspace/ui/environment_panel.rs`: `actions`
  for Disconnected; the note shown; no link.
- `crates/harness-app/src/workspace/environments.rs`: `env_link` returns
  no link while Disconnected; `rail_tip` gains the disconnected count
  ("Environment · 1 disconnected"); every other `EnvState` match updated.
  The sidebar and rail go through `mark` / `worst` and need nothing else.
- `crates/worktrees/src/hooks.rs`: the start template's report-key list
  gains `disconnected=1`, and
  `the_start_template_explains_the_report_file` checks it.
- `CHANGELOG.md`: Unreleased line, for example "Start scripts can report
  `disconnected=1`: the environment shows Disconnected, without its link,
  until they report `disconnected=0`."

**Done when.** `task-env` tests cover: `disconnected` parsed, the last
value wins, `carry_over` drops it; Disconnected with the runner alive and
with `launching`; `disconnected=1` with a dead runner is Left running;
Stopping wins over it; `mark` is Amber. App tests: `actions(Disconnected)`
is Redeploy, Stop, Show output; `env_link` is `None` while Disconnected;
`rail_tip` counts disconnected. `cargo test` passes at the root and in
`crates/harness-app` (built from its own folder); clippy is clean.

**Files.** `crates/task-env/src/report.rs`, `crates/task-env/src/state.rs`,
`crates/harness-app/src/workspace/environments.rs`,
`crates/harness-app/src/workspace/ui/environment_panel.rs`,
`crates/worktrees/src/hooks.rs`, `CHANGELOG.md`.

### 2. The machine and the compose plan

**Goal.** `task-env` can store the one machine and can read a project's
compose file into the plan the built-in backend runs: which files, which
service and port to link, the override that keeps every port off the
machine's network, and the dialog's warnings. Pure Rust, unit-tested, not
called yet.

**Changes**

- `crates/task-env/Cargo.toml`: `serde_yaml_ng = "0.10"` (already used by
  `crates/factory`).
- `crates/task-env/src/machine.rs` (new): `Machine { name, host, user,
  port, key, folder }`.
  - Validation, the Settings rules: host required and only
    `[A-Za-z0-9._@:-]`; port 1 to 65535; no newline in folder. Each error
    names its field, for the note under it.
  - Defaults: `display_name()` is the host when name is empty; folder is
    `openorchestra` when empty (relative to the remote home; absolute used
    as is).
  - `load` / `save` / `remove` of `<data_dir>/environments/machine.json`
    under the environments lock (`crate::lock`), atomic write
    (`write_atomic`). An unreadable or unparsable file is an error and is
    never written over.
  - `known_hosts(data_dir)`: `<data_dir>/environments/known_hosts`.
  - `ssh_args(data_dir)`: `-o BatchMode=yes -o ConnectTimeout=10
    -o ServerAliveInterval=5 -o ServerAliveCountMax=3
    -o StrictHostKeyChecking=accept-new
    -o UserKnownHostsFile="<app known_hosts> ~/.ssh/known_hosts"`, plus
    `-p`, `-l`, `-i <key> -o IdentitiesOnly=yes` when set.
- `crates/task-env/src/compose.rs` (new): `compose_file(worktree)` (first
  of `compose.yaml`, `compose.yml`, `docker-compose.yaml`,
  `docker-compose.yml`) and `plan(worktree) -> Result<ComposePlan, String>`
  with `files` (plus a `compose.override.yaml` / `docker-compose.override.yml`
  beside it, in that order), the linked `service` and `target`, the
  `override_yaml`, and `warnings`.
  - Link choice: the `openorchestra.port` label (more than one is an
    error), else the only service with ports at its first port's container
    port, else the two spec errors ("no service in … publishes a port …",
    "several services publish ports (…) …").
  - `network_mode: host` on any service is an error naming it.
  - Port syntaxes: `"3000"`, `"3000:3000"`, `"127.0.0.1:3000:3000"`,
    `"3000/tcp"`, ranges (first port), long syntax `target:`;
    `${VAR:-d}` / `${VAR-d}` take the default; any other interpolation in
    the linked port is an error naming it. Labels as a map or a list.
  - `include:` and `extends:` are not followed.
  - Override: `ports: !reset []` on every service with ports and
    `ports: !override ["127.0.0.1::<target>"]` on the linked one. Built as
    text (the tags must survive), checked by tests.
  - Warnings: each `env_file` path and a root `.env` that git ignores or
    that is missing ("compose.yaml reads .env, which git ignores, so it is
    not sent." / "…, which is missing, so …"). Git is asked with
    `git check-ignore`; error text says which file.
- `crates/task-env/src/lib.rs`: export both modules.

**Done when.** Unit tests cover every rule above: each link-choice case and
error, every port syntax, labels as map and list, `${VAR:-d}` and
`${VAR-d}`, other interpolation refused, `network_mode: host` refused, the
override text, the override-file pairing, the `.env` and `env_file`
warnings (ignored and missing). `machine.rs` tests: validation of each
field, defaults, save then load under the lock, an unreadable file is
left byte-for-byte as it was, `ssh_args` with and without each optional
field. `cargo test` and clippy pass at the root; `task-env` builds for
Windows.

**Files.** `crates/task-env/Cargo.toml`, `crates/task-env/src/machine.rs`,
`crates/task-env/src/compose.rs`, `crates/task-env/src/lib.rs`.

### 3. The shipped stop script and the `OO_REMOTE_*` values

**Goal.** The app ships `remote-stop.sh`, which removes everything a
built-in environment made on the machine and exits 0 only when a check
shows nothing left. `builtin.rs` gives the values an environment's record
carries so that the stop copy (and an older build) can reach the machine.
The script test harness is set up here.

**Changes**

- `crates/task-env/src/builtin/remote-stop.sh` (new, bash):
  - reads `OO_REMOTE_*` and `HARNESS_ENV_NAME`; a missing value fails with
    a clear message;
  - builds the SSH option list from them (same list as
    `Machine::ssh_args`) in a small `ssh` wrapper in a short
    `/tmp/oo-remote.XXXXXX` control folder;
  - connects with three tries, 10 s timeout each, 5 s apart; on failure
    "could not reach <name>: <ssh's message>" and a non-zero exit (well
    inside M1's 120 s stop limit; the whole stop finishes within 60 s);
  - a host-key failure exits non-zero with ssh's message;
  - `docker compose -p NAME down -v --rmi local --remove-orphans` (with the
    compose files and override when the folder is there, by project name
    otherwise), `rm -rf` `<folder>/<name>/` and `<folder>/<name>.oo/`;
  - the "anything left" check: `docker compose ls -a --filter name=^NAME$`,
    `ps -a`, `docker volume ls -q` and `docker network ls` with the
    `com.docker.compose.project=NAME` label, `test -d` on both folders.
    Exit 0 only from a check that ran and saw nothing; a failed ssh or
    docker call during the check is "cannot tell", never success.
- `crates/task-env/src/builtin.rs` (new): `REMOTE_STOP` (`include_str!`),
  `stop_script() -> Script` (`remote-stop.sh`), and
  `remote_env(machine, plan, data_dir) -> Vec<(String, String)>` with
  `OO_REMOTE_NAME`, `OO_REMOTE_HOST`, `OO_REMOTE_USER`, `OO_REMOTE_PORT`,
  `OO_REMOTE_KEY`, `OO_REMOTE_FOLDER`, `OO_REMOTE_KNOWN_HOSTS`,
  `OO_REMOTE_COMPOSE_FILES` (newline-separated, relative to the worktree),
  `OO_REMOTE_SERVICE`, `OO_REMOTE_TARGET_PORT`. Also
  `machine_from_env(env)` reading an open record's copy back (for the
  dialog and Redeploy in item 7).
- `crates/task-env/tests/remote_scripts.rs` (new, `#![cfg(unix)]`): the
  harness (see Notes) and the stop tests.
- `crates/task-env/src/lib.rs`: export `builtin`.

**Done when.** Script tests: stop runs `down -v --rmi local` with the
project name and the files, removes both folders, checks, exits 0; with
the folder gone it downs by project name; leftovers it cannot remove give
a non-zero exit; a check that cannot run never exits 0; an unreachable
machine fails with "could not reach" after three tries, within 60 s; a
host-key failure exits non-zero. A unit test pins that `remote_env` then
the script's option list equals `Machine::ssh_args` for the same machine
(with and without user, port and key). `remote_env` / `machine_from_env`
round-trip. `cargo test` and clippy pass at the root.

**Files.** `crates/task-env/src/builtin.rs`,
`crates/task-env/src/builtin/remote-stop.sh`,
`crates/task-env/tests/remote_scripts.rs`, `crates/task-env/src/lib.rs`.

### 4. The shipped start script: first start, sync, tunnel, logs

**Goal.** The app ships `remote-start.sh`. On a reachable machine it sends
the worktree, brings the compose stack up detached under the environment's
name with nothing on the machine's network, tunnels the linked port to
`HARNESS_ENV_PORT`, keeps edits in step with `stale`, and follows the
logs. In this item a dropped connection simply ends the script non-zero
(Left running); item 5 replaces that with Disconnected and the check.

**Changes**

- `crates/task-env/src/builtin/remote-start.sh` (new, bash), from
  `sbx-start.sh` (see Notes for what is kept and dropped):
  - reads `OO_REMOTE_*`, fails clearly on a missing one; the same `ssh`
    wrapper and ControlMaster as the stop script;
  - `mkdir -p` `<folder>/<name>/` and `<folder>/<name>.oo/`; sends
    `$HARNESS_ENV_DIR/compose.override.yaml` to `<name>.oo/`;
  - sync: M3's rule (files git does not ignore, minus `.git` and
    `.harness`; deletions mirrored only for files sent before);
  - `report id=<name>@<host>` before the first `up`;
  - `docker compose -p "$HARNESS_ENV_NAME" -f <each file> -f <override> up -d
    --build --remove-orphans` (in place on an existing project: same
    volumes);
  - the publisher check after `up` (Go template
    `{{.Service}}{{range .Publishers}} {{.URL}}:{{.PublishedPort}}->{{.TargetPort}}{{end}}`):
    a port not on `127.0.0.1` stops the stack and fails with "service <s>
    publishes port <n> on <machine>'s network. openOrchestra keeps
    environments private: remove that port.";
  - `docker compose -p NAME port <service> <target>` →
    `ssh -O forward -L $HARNESS_ENV_PORT:127.0.0.1:<n>`;
  - `docker compose -p NAME logs -f --no-color` in the tab;
  - the linked service stopping while connected ends the script with "the
    linked service <s> stopped (status N)";
  - `stale=1` when an edit waited more than 5 s, `stale=0` after a later
    sync succeeded;
  - HUP (`cleanup`) closes the master and leaves the stack running.
- `crates/task-env/src/builtin.rs`: `REMOTE_START`, `start_script() ->
  Script` (`remote-start.sh`).
- `crates/task-env/tests/remote_scripts.rs`: start tests; the shared-code
  test (option list identical in both scripts).

**Done when.** Script tests: first start sends the files and runs `up -d`
with the project name and both `-f` files; `id=` is reported before `up`;
the tunnel forward uses the `port` answer; an edit is sent and `stale` goes
1 then 0; a git-ignored file is never sent; a deleted file is deleted
there; a publisher off `127.0.0.1` fails the start and brings the stack
down; the linked service stopping ends the script with the note; a
missing `OO_REMOTE_*` fails before any ssh; HUP leaves the stack running.
`cargo test` and clippy pass at the root.

**Files.** `crates/task-env/src/builtin/remote-start.sh`,
`crates/task-env/src/builtin.rs`, `crates/task-env/tests/remote_scripts.rs`.

### 5. The shipped start script: losing the connection

**Goal.** When the master drops, the start script reports
`disconnected=1` with "lost the connection to <machine>; retrying",
retries forever with backoff, and on reconnect checks the machine before
saying anything else: running stack → Running again, stopped stack → Left
running, nothing left → Ended, leftovers → removed then Ended. A Start
does not run this check: it brings whatever stack is there up in place
(a stopped stack comes up again, never Left running).

**Changes**

- `remote-start.sh`:
  - a dropped master (found within about 20 s by `ServerAliveInterval=5` ×
    3) reports `disconnected=1` and the note with the attempt number;
    reconnect backoff 2 s doubling to 30 s, never giving up;
  - edits pile up while disconnected (`stale=1` stays) and the first sync
    after reconnecting clears it;
  - the check, run on reconnect after a drop while running (never at a
    Start, which brings the stack up in place): linked container running → re-open the tunnel (cancel
    and re-add when the port changed), resend, follow the logs again,
    `disconnected=0`; containers exist but the linked one is not running →
    `disconnected=0`, note "the stack stopped on <machine> while
    disconnected", exit non-zero; nothing left (no containers, volumes or
    network of the project, no copy folder) → `gone=1`, exit 0; the
    project gone but leftovers there → remove them as stop does, check
    again, `gone=1` only when that check shows nothing; a failed removal →
    non-zero, no `gone`; an ssh or docker failure during the check → stay
    Disconnected and keep retrying;
  - `Host key verification failed` → exit non-zero with ssh's message.
- `crates/task-env/tests/remote_scripts.rs`: the tests below; the
  shared-code test extended to the check and the removal.

**Done when.** Script tests: a dropped master reports `disconnected=1`,
then on reconnect each outcome: running → `disconnected=0` and the stack
untouched; stopped → non-zero exit with the note; nothing left → `gone=1`,
exit 0; leftovers → removed, then `gone=1`; a failed removal → non-zero,
no `gone`; a check that cannot run never reports `gone`; a host-key
failure exits non-zero; the check code in start and stop is identical.
`cargo test` and clippy pass at the root.

**Files.** `crates/task-env/src/builtin/remote-start.sh`,
`crates/task-env/tests/remote_scripts.rs`.

### 6. Settings > Environments

**Goal.** A new Settings section, **Environments**, between Factory and
Notifications, where the user saves one machine, tests the connection and
removes it. Nothing uses the machine until item 7; the section's text
already says what it is for.

**Changes**

- `crates/harness-app/src/workspace.rs`: `SettingsSection::Environments`
  ("Environments") in `ALL` after Factory; the existing Remote section is
  untouched.
- `crates/harness-app/src/workspace/ui/settings_environments.rs` (new;
  `settings.rs` is 2000 lines), registered where `settings.rs` dispatches
  sections:
  - the blurb, the fields (Name, SSH host, User, Port, Key file, Folder)
    with their hints, **Save** (`Machine::save`, field notes from
    validation), **Test connection**, **Remove machine** with its
    confirmation ("Remove build-box? Environments open on it keep running
    until you stop them." / Cancel / Remove);
  - on Windows: "Environments need macOS or Linux" and disabled fields.
- `crates/harness-app/src/workspace/environments.rs` (or a small sibling
  module): the Test connection job off the UI thread: `ssh <ssh_args>
  <host> bash -s` with a checks script, in order: connects (key or agent
  only); `bash`, `rsync`, `docker compose version` work without `sudo`;
  Compose 2.24.4 or later. One result line: "Connected. Docker Compose
  <v>, rsync <v>" or the first failure ("ssh: Permission denied
  (publickey)", "docker compose not found on build-box", "Docker Compose
  2.20.2 is too old: 2.24.4 or later is needed", "rsync not found on
  build-box: install it there"). A changed host key says "the host key of
  <host> changed. If that is expected, remove its line from <path>". The
  first success records the host key in the app's `known_hosts`
  (`accept-new`). The pure part (reading the checks' output into the line,
  the version compare) is a function with unit tests.
- `CHANGELOG.md`: Unreleased line for the section.

**Done when.** App unit tests: the section is in `ALL` after Factory; the
result-line parser gives each line above from canned output; the version
compare (2.24.3 refused, 2.24.4 and 5.5.0 accepted). `cargo test` passes in
`crates/harness-app` (own folder) and at the root. In a scratch app:
saving shows field notes for a bad host and port; with the owner's machine,
Test connection shows the versions, and a wrong host and a missing compose
plugin each show their line.

**Files.** `crates/harness-app/src/workspace.rs`,
`crates/harness-app/src/workspace/ui/settings_environments.rs`,
`crates/harness-app/src/workspace/ui/settings.rs`,
`crates/harness-app/src/workspace/environments.rs`, `CHANGELOG.md`.

### 7. The built-in backend in the Environment tab

**Goal.** A project with no start scripts, a compose file at the member's
root and a saved machine gets an Environment row "on <machine>". Start
always asks first, then runs the shipped script pair through M1's Start
path; Redeploy continues without asking; an open record keeps its backend
and its own copy of the machine until it closes.

**Changes**

- `crates/task-env/src/files.rs`: write `compose.override.yaml` into
  `state/` (`HARNESS_ENV_DIR`) atomically.
- `crates/harness-app/src/workspace/environments.rs`:
  - backend choice per member: scripts when the start phase is not empty;
    else built-in with a compose file and a saved machine; else none. An
    open record with `OO_REMOTE_HOST` in its `env` is built-in whatever the
    project has now. The poll collects compose presence per member worktree
    and the machine (see Notes);
  - `env_start`: for built-in, before `load_trusted_bytes`. On a
    non-redeploy Start: `compose::plan` (an error is the note, and nothing
    is asked), then raise `EnvConsentPrompt` with the machine from the
    open record's `env` (`machine_from_env`) or from Settings for a closed
    one, the plan, the port and the name, captured now. `auto` never starts
    a built-in member;
  - `env_start_builtin(task_id, repo, machine, plan, redeploy)`: what
    `env_start` does after approval, with `start = [start_script()]`,
    `stop = [stop_script()]`, `has_stop_copy = true`, `env` extended with
    `remote_env`, the override written to `state/`;
  - Redeploy of a built-in record: no prompt; reuses the record's
    `OO_REMOTE_*` machine and folder and re-plans the compose file; with no
    compose file it fails with "<repo>: no compose file" and leaves the
    record as it was;
  - "has no start script" stays for the scripts path only;
  - `no_start_line` lists only members with neither backend; a new line
    "<repo> has a compose file. Add a machine in Settings to run it there."
    for members missing only a machine.
- `crates/harness-app/src/workspace.rs`: `EnvConsentPrompt { task_id,
  repo, machine, plan, port, env_name }` beside `HookTrustPrompt`.
- `crates/harness-app/src/workspace/ui/dialogs.rs`: the consent dialog,
  text as in the spec ("Send <repo> to <machine>?", user@host, port when
  not 22, folder, what is and is not sent, the warnings, the
  `localhost:<port>` link, what Stop removes). **Send and start** hands the
  captured machine and plan to `env_start_builtin`. **Don't start**,
  Escape or closing: nothing starts, note "start skipped: not sent to
  <machine>". One dialog per environment: a second Start focuses it.
- `crates/harness-app/src/workspace/ui/environment_panel.rs`: "on
  <machine>" on built-in rows (the record's copy when open, Settings'
  otherwise); the Add a machine line with its button opening Settings on
  Environments.
- `crates/harness-app/src/workspace/ui/center.rs`: the Start with the task
  chip's tooltip adds "Projects without start scripts do not start with
  the task" when the project has none.
- `docs/plans/2026-12-05-task-environments.md`: milestone 5 marked built,
  its "Done when" reworded as in the spec's Validation (the cable test);
  the open question "Which built-in backend" answered (remote machine,
  2026-12-06); the Constraints quote of the pitch gains the built-in
  backend.
- `CHANGELOG.md`: item 6's line replaced by the spec's one line.

**Done when.** App unit tests: backend choice (scripts win; compose plus
machine is built-in; compose without a machine gives the Add a machine
line; an open built-in record stays built-in after scripts are added); the
consent prompt is raised on Start and not on Redeploy or auto-start;
approval hands the captured machine to the launch (a Settings change
between prompt and approval does not change it); Don't start sets the
note and starts nothing; a second Start while the dialog is open raises no
second one; Redeploy with no compose file leaves the record unchanged;
the row and line texts. `cargo test` passes in `crates/harness-app` (own
folder) and at the root; clippy clean. In a scratch app with the owner's
machine, every real-machine box of the spec's Validation passes: the row
and dialog, Don't start sends nothing, Send and start runs with only
`127.0.0.1` ports on the machine, edits and deletions reach it, the cable
test (Running again; Ended after `down -v` there; Left running after a
stop there, recovered by Start), sleep and wake, two tasks at once, Stop
removes everything and fails Left running when unreachable then Retry
closes it, archive removes the stack first, relaunch while Running and
while Disconnected does not ask, a project with scripts and a compose file
still uses its scripts. CHANGELOG and plan-doc wording updated.

**Files.** `crates/task-env/src/files.rs`,
`crates/harness-app/src/workspace/environments.rs`,
`crates/harness-app/src/workspace.rs`,
`crates/harness-app/src/workspace/ui/dialogs.rs`,
`crates/harness-app/src/workspace/ui/environment_panel.rs`,
`crates/harness-app/src/workspace/ui/center.rs`,
`docs/plans/2026-12-05-task-environments.md`, `CHANGELOG.md`.

## Coverage

Every Behavior, Approach, Decision and Validation entry of the spec, and
the items that deliver it. The spec's Open questions are answered and are
not requirements.

| Requirement | Items |
| --- | --- |
| **Behavior** | |
| Settings: an Environments section between Factory and Notifications holding one machine; Remote untouched | 6 |
| Settings: fields and defaults (Name defaults to host; Folder defaults to `openorchestra`, absolute as is) | 2, 6 |
| Settings: Save writes `environments/machine.json`; bad host, port or folder refused with a note under the field | 2, 6 |
| Settings: Test connection off the UI thread, same SSH options, checks in order, one result line | 2, 6 |
| Settings: Remove machine confirmation; open environments keep their machine | 6, 7 |
| Settings changes never redirect an open environment | 3, 7 |
| Settings on Windows: "Environments need macOS or Linux", fields disabled | 6 |
| Which projects: scripts win; compose file (first of four names) plus saved machine is built-in; else none | 2, 7 |
| An open record keeps its backend (`OO_REMOTE_HOST` in `env`) until it closes | 7 |
| Row state line "on <machine>" | 7 |
| "No start script" line lists only members with neither; "Add a machine" line and button | 7 |
| Consent dialog on every Start of a built-in environment, before any record is written; its text | 7 |
| Dialog uses Settings' machine for a closed record, the record's copy for an open one | 3, 7 |
| Dialog warnings for ignored or missing `env_file` / `.env` | 2, 7 |
| Send and start uses the captured machine and plan; Don't start / Escape / close start nothing with "start skipped" note | 7 |
| One dialog per environment; a second Start focuses it | 7 |
| Redeploy, reconnects, relaunch, Stop, archive and Retry do not ask | 5, 7 |
| Built-in projects never auto-start; the chip tooltip says so | 7 |
| Disconnected state: precedence, amber, Redeploy / Stop / Show output | 1 |
| Disconnected: no link, the note, rail tooltip count, amber sidebar dot | 1 |
| `disconnected=` is a general report key; Redeploy drops it | 1 |
| Cable: Disconnected within about 20 s; backoff 2 s to 30 s, never giving up | 5 |
| Reconnect check: running → Running with the same link, nothing restarted | 5 |
| Reconnect check: stopped → note, non-zero exit, Left running; Start brings it up in place | 4, 5 |
| Reconnect check: nothing left → `gone=1`, Ended; Start makes a new stack | 5 |
| Reconnect check: leftovers removed then `gone=1`; a failed removal is non-zero, never Ended | 5 |
| Start script dying while disconnected → Left running; Start asks, then the check | 5, 7 |
| A changed host key is not a drop: non-zero exit, Left running | 3, 5 |
| Stop: `down -v --rmi local`, both folders removed, checked; record closes | 3 |
| Stop on an unreachable machine: three tries, "could not reach", Left running | 3 |
| Archive and remove run the same stop; failure goes to "Left running from removed tasks" with Retry | 3, 7 |
| One folder pair per environment on the machine | 4 |
| Compose project name is `HARNESS_ENV_NAME` | 4 |
| Nothing published on the machine's network: override plus tunnel | 2, 4 |
| Which service the link goes to; errors before asking | 2, 7 |
| `network_mode: host` fails Start before asking | 2, 7 |
| After-`up` publisher check stops the stack and fails | 4 |
| Detached `up`; `logs -f` in the Start tab | 4 |
| Linked service crash while connected ends the script with a note | 4 |
| Staleness: `stale=1` after 5 s, `stale=0` after a later sync; piles up while disconnected | 4, 5 |
| Edge: no machine saved while open keeps working from the record's copy | 3, 7 |
| Edge: compose file removed: Redeploy fails "no compose file", record unchanged; Stop works | 3, 7 |
| Edge: two tasks on one machine are independent | 4, 7 |
| Edge: Mac sleeps → Disconnected on wake, then the check | 5 |
| Edge: app quits and relaunches: nothing stops, nothing asks | 7 |
| Edge: Windows has no built-in backend | 6, 7 |
| Edge: an older build can still Stop a built-in environment | 3 |
| **Approach** | |
| `remote-start.sh` / `remote-stop.sh` from the sbx scripts | 3, 4, 5 |
| `builtin.rs`: `REMOTE_START`, `REMOTE_STOP`, `remote_env` (`OO_REMOTE_*`) | 3, 4 |
| `machine.rs`: model, validation, locked atomic load and save, `ssh_args` | 2 |
| `compose.rs`: `plan` with files, link, override and warnings; `serde_yaml_ng` | 2 |
| `report.rs` `disconnected`; `state.rs` Disconnected | 1 |
| `files.rs`: write `compose.override.yaml` into `state/` | 7 |
| One SSH option set for Test connection, start and stop | 2, 3, 4, 6 |
| Host keys: trust on first use in the app's `known_hosts`; changed key never accepted, Settings says how to fix | 2, 3, 6 |
| App: `env_start` backend branch, `env_start_builtin`, Redeploy without prompt | 7 |
| App: `EnvConsentPrompt`, `SettingsSection::Environments`, dialog, settings module, panel, chip tooltip | 6, 7 |
| Docs: plan doc milestone 5, open question, Constraints quote | 7 |
| CHANGELOG Unreleased line | 1, 6, 7 |
| **Decisions** | |
| 1. Remote Docker machine, not built-in `sbx` | 2, 3, 4, 5, 6, 7 |
| 2. Consent on every Start; Redeploy, reconnects, relaunch do not ask | 7 |
| 3. Disconnected is a new state; Ended only after a check found nothing | 1, 5 |
| 4. Built-in is an app-shipped script pair run by M1 | 3, 4, 5, 7 |
| 5. Scripts win; an open record keeps its backend | 7 |
| 6. One machine in Settings | 2, 6 |
| 7. Machine in `environments/machine.json` | 2 |
| 8. Open records carry their machine in `env` | 3, 7 |
| 9. No ports on the machine's network | 2, 4 |
| 10. Link choice: label, else the only service with ports | 2 |
| 11. What is sent is M3's rule; ignored files not sent, dialog warns | 2, 4, 7 |
| 12. Stop removes everything | 3 |
| 13. The stack runs detached | 4 |
| 14. Host keys trusted on first use, changed key never accepted | 2, 3, 6 |
| 15. No auto-start for built-in projects | 7 |
| 16. Disconnected is amber, link hidden, Redeploy / Stop / Show output | 1 |
| 17. Remote needs bash, rsync, Docker Compose 2.24.4+ without sudo; nothing installed | 4, 6 |
| 18. Settings section named Environments, separate from Remote | 6 |
| **Validation, automated** | |
| `compose.rs` tests | 2 |
| `state.rs` / `report.rs` tests for Disconnected | 1 |
| `machine.rs` tests; `ssh_args` matches the scripts' list | 2, 3 |
| Script tests with stub `ssh` and `docker` (start, sync, tunnel, drop and each reconnect outcome, publisher check, stop, unreachable, host key, HUP) | 3, 4, 5 |
| App unit tests (backend choice, prompt on Start not Redeploy, captured machine, texts, `rail_tip`) | 1, 7 |
| **Validation, scratch app and real machine** | |
| Settings: save, Test connection versions, wrong host and missing compose lines | 6 |
| Row "on <machine>", dialog, Don't start sends nothing, Send and start Running with only `127.0.0.1` ports | 7 |
| Uncommitted edit and deletion reach the machine | 7 |
| Cable test: Disconnected then Running; Ended after `down -v`; Left running then Start after a stop | 7 |
| Sleep and wake: Disconnected briefly, then Running | 7 |
| Two tasks at once: both Running, own links, each Stop removes only its own | 7 |
| Stop removes everything; Stop off the network is Left running; Retry closes it | 7 |
| Archive removes the stack before the worktree | 7 |
| Relaunch while Running and while Disconnected does not ask | 7 |
| A project with scripts and a compose file still uses its scripts | 7 |
| CHANGELOG line, plan-doc wording, app text style | 1, 6, 7 |
