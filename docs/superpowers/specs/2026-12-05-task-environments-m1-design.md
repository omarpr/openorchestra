# Task environments M1: the contract

Status: revised with the owner's answers, 2026-12-05. Linear OO-1. Milestone 1
of `docs/plans/2026-12-05-task-environments.md`.

The ticket's six open questions are answered by the owner (see Decisions).
Two answers change what the ticket and the plan describe, and this spec
supersedes both on these points:

- **Placement.** The ticket's "Environment section at the top of the Ports
  tab" is replaced by a separate **Environment tool tab** on the tools rail.
  The Ports tab gets no environment section.
- **Start with the task.** M1 ships the plan's per-project "start with the
  task" switch beside Start on demand.

## Problem

A task should be able to have an **environment**: a running copy of the
project for that task's worktree, started by the project's own scripts, with
a link shown on the task, that goes away with the task. Milestone 1 builds the
generic contract between the app and those scripts. It needs no vendor
account and ships no ready-made scripts. Later milestones (`sbx`, Fly, a
built-in remote machine) sit on top of the record, states and actions built
here.

The hard requirement behind the design is the plan's first anti-goal: a paid
environment nobody knows is running. So the app tracks every environment in a
record that outlives the start script, and stopping runs a copy of the stop
script approved when the environment started.

## Names used in this spec

- **Start tab**: the terminal tab on the task where the start script runs in
  the foreground (the ticket's "Environment tab"). Its title in the app is
  `Environment` (`Environment: <repo>` in a task with several environments).
- **Environment tool tab**: the new tab on the tools rail at the window's
  right edge, beside Files, Git, Review, Ports and Devices. Its title in the
  app is `Environment`. The two live in different strips (task tabs vs tools
  rail), so they share the word.

## Behavior

### Scripts

- The scripts editor gains two phases beside setup and teardown: **start**
  and **stop**. Same editor, same storage (`<data_dir>/hooks/<repo>.toml`,
  scripts in `<data_dir>/hooks/<repo>/scripts/start.sh` and `stop.sh`), same
  approval step. Approval covers all four phases together, as it covers setup
  and teardown today: one fingerprint, one prompt.
- Start and stop get every `HARNESS_*` value setup gets, plus:
  - `HARNESS_ENV_NAME`: stable name for this environment, safe as a remote
    resource name (see Approach).
  - `HARNESS_ENV_PORT`: a local port reserved for this environment, the same
    on every start for the life of the task.
  - `HARNESS_ENV_FILE`: the report file.
  - `HARNESS_ENV_DIR`: a folder for the script's own state. It persists
    across starts of the same environment and is deleted when the record
    closes after its task is gone.
- The script appends `key=value` lines to `HARNESS_ENV_FILE`. The last value
  of a key wins. Unknown keys and lines without `=` are ignored. Keys:
  - `url=` the link to show. Absent: `http://localhost:$HARNESS_ENV_PORT`
    once something accepts connections on that port.
  - `id=` the backend's identifier, shown when something is left running.
  - `note=` one line shown beside the state.
  - `stale=1` the environment shows older code than the worktree. `stale=0`
    or a Redeploy clears it. The app does not detect staleness itself in M1.
  - `expires=` epoch seconds when the backend ends the environment.
  - `gone=1` nothing is left on the backend.

### The "Start with the task" switch

- Per project. Shown in the scripts editor's bar when the Start phase is
  open: a toggle chip **Start with the task**, off by default. Toggling it
  does not ask for approval again (it is not part of the hooks file; see
  Approach).
- When a **task is created** or an archived **task is restored**, each member
  repo whose project has the switch on and has a start script is started
  after that task's setup finishes. Outcomes:

  | Setup outcome | Auto-start |
  | --- | --- |
  | Setup runs in the shell and exits 0 | Start each switched-on member, as if Start was pressed. |
  | Setup exits non-zero | Nothing starts. Note: "environment not started: setup failed". |
  | No setup scripts at all (task or members) | Start right away. |
  | Hooks need approval: user picks Trust and run | Setup runs, then the row above applies. |
  | Hooks need approval: user picks Don't run or dismisses | Nothing starts (start shares the approval). |
  | Setup could not be typed into its shell tab | Nothing starts; the existing error note stands. |
  | No tmux, or Windows | Nothing starts. Note: "Environments need tmux". |
  | App quits before setup finishes | Nothing starts on relaunch. The user presses Start. |

- Plain project worktrees never auto-start (they get no environments in M1).
  Selecting a task or relaunching the app never starts anything.

### Environment tool tab

A new tool on the tools rail, below Ports and above Devices, titled
`Environment`. It shows, for the selected task:

```
web        ● Running   localhost:41207   expires in 5h
           [Open]  [Copy link]  [Redeploy]  [Stop]  [Show output]
api        ○ Stopped
           [Start]
```

- One row per member repo whose project has a start script (one environment
  per member, each with its own port and Start tab). In a single-repo task the
  repo name is still shown.
- A row shows the state, the link (or `id` when there is no link), the
  `note`, "stale" when reported, and "expires in …" when `expires` is set
  ("expired" once it is in the past). Buttons depend on the state (table
  below).
- Members without a start script are listed under the rows as one line,
  "No start script: <repo>, <repo>", with an **Edit scripts** button that
  opens the scripts editor on that project's Start phase.
- A task with no start scripts at all shows only that line and the button.
- Without tmux or on Windows, every Start button is disabled and the tab says
  "Environments need tmux".
- **Show output** with no live Start tab expands the row in place to show the
  last 40 lines of the start log, or of the stop log after a stop.
- **Left running from removed tasks**: when the Left running list has entries
  whose task is gone, they are listed under that heading at the bottom of the
  Environment tool tab, whatever is selected (a task, a project, a plain
  worktree). Each entry shows the environment name, `id`, last link, the stop
  output and **Retry**. **Dismiss** drops an entry without running anything,
  after a confirmation that names the `id`. When nothing task-like is
  selected the tab shows only this list, or "Environments belong to tasks"
  when it is empty.
- **Rail badge**: the Environment rail icon carries a count, like Git and
  Ports: the number of the selected task's open records, colored by the worst
  state (rule below). When there are entries in "Left running from removed
  tasks", the badge is red and counts those too, so the list is findable from
  any selection. The tooltip reads "Environment · 2 running" or
  "Environment · 1 left running".

### Sidebar mark

A small dot on the task's sidebar row. Green: Running. Amber: Starting or
Stopping. Red: Failed or Left running. No dot: Stopped or Ended. Several
environments show the worst one (red over amber over green).

### Start tab

The start script runs in the foreground in a terminal tab on the task, titled
`Environment` (`Environment: <repo>` in a task with several environments).
After the script exits the tab stays with its output and a final line
`=== start exited (status N) ===`; it closes on the next Start, Redeploy or
Stop. Ports attributes the server's listener to the task, as for any tab.

### States

The environment is running exactly while its start script runs in the
foreground in the Start tab.

| State | When | Actions |
| --- | --- | --- |
| Stopped | No open record. | Start |
| Starting | Start script running, no `url` reported and the port not answering yet. | Stop, Redeploy, Show output |
| Running | Start script running, and a `url` was reported or the port answers. | Open, Copy link, Redeploy, Stop, Show output |
| Stopping | The stop copy is running. | Show output |
| Failed | Start script exited non-zero, reported no `id`, and the record is open. | Start, Stop, Show output |
| Ended | Start script exited and `gone=1` was reported. The record is closed. | Start, Show output |
| Left running | Record open, start script not running, and any of: an `id` was reported, it exited 0 without `gone=1`, it never wrote an exit status (tmux server killed, reboot, crash), or the last stop failed. | Start, Stop (Retry in the list), Show output |

Ended shows until the next Start. Stopped is what a closed record shows
otherwise.

### Actions

- **Start** (on demand, or by the switch above). Loads the project's hooks
  with `HooksConfig::load_trusted`. Unapproved scripts raise the approval
  prompt, worded for start ("Start the environment with scripts from
  <repo>?", buttons **Don't start** and **Trust and start**). Nothing starts
  until approved, and approving starts the environment; it does not re-run
  setup. Then Start opens a record (or reuses the open one), copies the
  approved stop script into it, reserves the port, and runs the start script
  in the Start tab. Start on a record that is already open (Failed, Left
  running) keeps the record and its last `id`.
- **Stop**. Runs the record's stop copy off the UI thread (state Stopping),
  with output to the record's stop log. On success, or when the record has no
  stop copy, it ends the Start tab and closes the record (Stopped). On
  failure or after 120 s it ends the tab, keeps the record open and marks it
  Left running with the stop output.
- **Redeploy**. Ends the Start tab and runs start again without running stop.
  The record stays open and keeps its `id`; the report file keeps only `id`,
  the other keys (including `stale`) are dropped. Start scripts must
  therefore be safe to run against an environment that already exists. The
  start page of the scripts editor says so in its template.
- **Show output**. Focuses the Start tab when it is live. Otherwise it
  expands the row in the Environment tool tab to show the last 40 lines of
  the start log, or of the stop log after a stop.
- **Open** opens the link in the system browser. **Copy link** copies it.

### Edge cases

- **Quit and relaunch**: quitting does not stop environments. On launch the
  app reads the records, re-attaches each live Start tab and resumes
  watching. A record whose start script is still running shows Running or
  Starting.
- **tmux server killed** (or reboot): the start script died without writing
  an exit status, so every open record shows Left running. Stop runs the stop
  copy and closes it.
- **Archive and remove**: before teardown and before git removes anything, the
  stop copy runs for every open record of the task, whatever its state. A
  failed stop does not stop the archive or removal: the record stays open in
  the Left running list and the end note says "environment <name> left
  running". Removing a task that is already archived runs nothing new for its
  environments: its records were stopped at archive, and Left running ones
  stay in the list.
- **Restore** of an archived task: environments start only through the
  switch, after setup, as on creation.
- **The project's stop script was edited or cleared** after Start: Stop still
  runs the copy taken at Start.
- **Start with no stop script**: allowed. Stop then ends the tab and closes
  the record; the editor's start template says a stop script is needed for
  anything the start script creates outside the Mac.
- **Reserved port already in use** at Start: start runs anyway and the note
  says "port N is in use by another program". Redeploy does not warn, since
  the old server may still be releasing it.
- **`gone=1` while the start script still runs**: nothing changes until it
  exits; then the record closes as Ended.
- **`expires` in the past**: the row says "expired". States are unchanged:
  the start script's own loop is what notices the backend ended.
- **An older app build** sharing `~/.openorchestra` (Dev and release) that
  saves a project's hooks TOML drops its `[start]` and `[stop]` phases, since
  it does not know them. Open records are unaffected (Stop runs the copy).
  The project's start and stop scripts stay on disk and the editor offers
  them again. Accepted for M1.
- **Plain project worktrees** (not tasks) get no environment in M1.

## Approach

### Headless crate `crates/task-env`

New crate, added to the root workspace `members` and to
`crates/harness-app/Cargo.toml`. No GPUI, no tmux calls. Builds and tests on
Linux, macOS and Windows (unix-only bits behind `cfg(unix)`, with Windows
returning "unsupported" where a process is needed). Modules:

- `name.rs`: `env_name(task_slug, repo, taken: &[String]) -> String`.
  `oo-<task-slug>-<repo>`, lowercased, anything outside `[a-z0-9-]` becomes
  `-`, dashes collapsed and trimmed, at most 48 characters (cut to 41 plus
  `-` and the first 6 hex of SHA-256 of the full name when longer), with
  `-2`, `-3` … appended when the name is held by another record.
- `ports.rs`: `reserve(store, name, is_free: impl Fn(u16) -> bool) -> u16`.
  Range 41000 to 41999. A name that has a port keeps it. Otherwise the lowest
  port no other name holds and `is_free` accepts (the app passes a bind test
  on `127.0.0.1`). The reservation is released when the task is removed and
  the record is closed.
- `report.rs`: `parse(text) -> Report { url, id, note, stale, expires, gone }`.
  Last key wins; `stale` and `gone` are true only for `1`; `expires` parses
  as `u64` or is ignored; whitespace around key and value trimmed; values are
  single lines. `carry_over(text) -> String` keeps only the last `id=` line,
  used at Start and Redeploy.
- `state.rs`: the pure state rule. Input: record open or closed with its
  outcome, `stopping`, `runner_alive`, exit status (`Option<i32>`), parsed
  report, `port_answers`, `last_stop_failed`. Output: one of the seven states.
  Every row of the States table is a unit test. Also `worst(states)` for the
  sidebar dot and rail badge color (red over amber over green over none).
- `record.rs`: `EnvRecord` and `EnvStore` at
  `<data_dir>/environments/environments.json`, written atomically (temp file
  plus rename). The Dev and release apps share `<data_dir>`, so every change
  is a transaction, `EnvStore::update(|store| …)`: under the lock file
  `<data_dir>/environments/.lock` (never renamed over) it re-reads the file,
  applies the change to that copy and writes it back, and the in-memory
  store becomes the result only once the write succeeded. A file that is
  there but cannot be read is an error, never written over. Start allocates
  the name and port and writes the open record in one transaction, and runs
  nothing unless it was saved. An instance never writes its own older copy
  back, so a removed record stays removed. Fields: `name`, `task_id`, `task_slug`, `task_name`, `repo`,
  `worktree`, `pane_key`, `tab_id`, `port`, `opened_at`, `open: bool`,
  `outcome` (`stopped` or `ended`, for a closed record), `has_stop_copy`,
  `last_report` (the last parsed report, so a gone task's row still has its
  `id` and link), `last_stop_error: Option<String>`. Plus the port map
  `name -> port`.
- `settings.rs`: `EnvSettings` at `<data_dir>/environments/settings.json`,
  `{ "start_with_task": ["<repo>", …] }`, atomic write, with
  `start_with_task(repo) -> bool` and `set_start_with_task(repo, on)`. A
  toggle is `set_saved(data_dir, repo, on)`, which sets that one project in
  the file under the same lock; auto-start reads the file again when it
  decides. Kept
  out of the hooks TOML because the approval fingerprint hashes that file's
  bytes (toggling would ask for approval again), and out of `prefs.json`
  because an older build rewriting prefs from its own struct would drop it.
- `files.rs`: the per-environment folder `<data_dir>/environments/<name>/`:
  `report` (`HARNESS_ENV_FILE`), `state/` (`HARNESS_ENV_DIR`), `stop.sh` (the
  copy), `start.d/` (the start copies), `run.sh` (the runner), `runner.pid`,
  `exit`, `start.log`, `stop.log`. Start reads the scripts once, through
  `HooksConfig::load_trusted_bytes`, which returns the bytes the approval
  check hashed; only those bytes are written and run, so a script edited
  between approval and launch never runs. `copy_stop_script` writes the
  approved stop bytes with mode 755, or removes a stale copy when there is
  none; `copy_start_scripts` writes the start bytes to `start.d/NN-<file>`
  and the runner runs those copies. A start script therefore sees `$0` in
  the environment's folder, not the project. With several stop scripts
  listed in the phase, they are copied to `stop.d/` and `stop.sh` runs each
  in order with `|| exit $?`.
- `runner.rs`: `format_runner(hook_env_map, env_vars, worktree, start_scripts)`
  returns the POSIX sh body of `run.sh`: write `$$` to `runner.pid`, remove
  `exit`, export every value (sorted), `cd` to the worktree, run each start
  script in order stopping at the first failure, write the status to `exit`,
  print `=== start exited (status N) ===`. `env_vars(record, dir)` returns the
  four `HARNESS_ENV_*` pairs.
- `autostart.rs`: the pure auto-start rule.
  `autostart_decision(setup: SetupOutcome, has_tmux) -> AutoStart` covering
  the switch's outcome table (`StartNow`, `Wait`, `Skip(reason)`), and
  `parse_setup_exit(text) -> Option<i32>` for the setup done file. Each table
  row is a unit test.
- `stop.rs`: `run_stop(runner: &impl CommandRunner, record, dir, hook_env,
  timeout)`: runs `stop.sh` in the user's interactive login shell (as
  `run_in_login_shell` in `hooks.rs` does), cwd the worktree when it still
  exists, else the environment folder, with the same values as start. Output
  goes to `stop.log`. Returns ok or the error with the log tail. A record
  started without a stop script stops ok; one whose copy is missing or
  unreadable fails, so it stays open. The app's stop then ends the Start
  tab's session with an exact tmux target (`=name`) and confirms it is gone;
  if it is not, the stop fails too. Start and stop of one environment never
  overlap: a per-environment gate is held by Start until its session exists
  and by the stop while it runs, and a Stop pressed before an archive is the
  archive's stop too, waited for before teardown. Each launch writes the
  Start tab's id to the folder's `launch` file once the old exit, pid and
  report are cleared; a poll (in either instance) reads `exit`,
  `runner.pid` and `report` as the record's only when `launch` names its
  tab. It depends
  on `worktrees` for `CommandRunner`, `HookEnv` and the login shell helper
  (made `pub` if needed).

### `crates/worktrees/src/hooks.rs`

- `HookScriptPhase` gains `Start` and `Stop` (`start.sh`/`stop.sh`, labels
  `start`/`stop`). `canonical_rel`, `script_template` (start's template
  explains the report keys, that start must be safe to run again on an
  existing environment, and that stop is needed for anything outside the
  Mac) and `classify_hook_script` cover all four.
- `HooksFile` gains `start` and `stop`, both
  `#[serde(default, skip_serializing_if = "HookPhase::is_empty")]` (a new
  helper), so a project without them writes the same TOML as today and its
  existing approval stays valid. `HooksConfig` gains `start` and `stop`;
  `load` reads them from both layers like setup (the legacy in-repo hooks
  file included, under the same approval).
- `load_trusted`: the empty check, the `Untrusted.scripts` list, and
  `fingerprint` include start and stop after setup and teardown. For a
  project with no start or stop scripts the fingerprint input is unchanged,
  so existing approvals hold (a test pins this). `HookTrust::trust` and
  `is_trusted` build the same four-phase config.
- `ensure_hook_script` and `clear_hooks` handle the new phases.
- `format_visible_setup_runner` and `write_visible_setup_runner` gain
  `done_file: Option<&Path>`. When given, the runner writes `$status` to it
  (temp file plus `mv`) just before its final `exit`. Existing callers pass
  `None` except the task path below.
- `teardown_hooks` in `lifecycle.rs` keeps its skip rule; it never applies to
  stop, which runs from the record.

### App (`crates/harness-app`)

- `src/workspace/environments.rs` (new): Start, Stop, Redeploy, Show output,
  Open, Copy link, Retry, Dismiss; the poll that refreshes states; the
  launch-time pickup; the pending auto-starts. Owns the `EnvStore`,
  `EnvSettings` and the watcher.
- **Starting the Start tab**: create the tmux session headless first:
  `tmux new-session -d -s <session> -c <worktree> <login shell> -c 'sh run.sh'`
  with `set-option remain-on-exit on`, and `pipe-pane -o 'cat >> start.log'`.
  `<session>` is `tmux::session_name(pane_key, tab_id)` with a fresh tab id
  from `PanesState::next_tab_id`, so the Ports tab attributes the server's
  listener to the task (`ports::in_scope` needs `<prefix><digits>`). Then add
  a terminal tab with that id titled `Environment`; the existing reattach
  path (live session, `attach_only`) attaches it. The record stores
  `pane_key` and `tab_id`.
- **Runner alive**: session live (`tmux::try_live_sessions`) and the pid in
  `runner.pid` alive (`kill -0`) and no `exit` file. `try_live_sessions`
  returning `None` (no server) counts as not alive.
- **Watching**: a `notify` watcher on `<data_dir>/environments/`, recursive,
  in the same shape as `status-watch` (watch the directory so rename writes
  are seen), feeding a channel drained on the workspace tick. Plus a 2 s poll
  while any record is open or an auto-start is pending, for runner liveness,
  the setup done files and the port check (`TcpStream::connect_timeout` to
  `127.0.0.1:<port>`, 200 ms, only while Starting). The poll runs off the UI
  thread.
- **Ending a tab** (Stop, Redeploy): `tmux::kill_session`, then remove the
  tab from the pane.
- **Approval from Start**: `HookTrustPrompt` gains
  `then: AfterTrust { Setup, Start { task_id, repo } }`.
  `trust_hooks_and_run` continues with `run_visible_setup_hooks` for
  `Setup` (today's behavior, and what a pending auto-start waits on) and with
  Start for `Start`. `render_hook_trust` in `ui/dialogs.rs` words the title,
  buttons and skip note from `then` ("start skipped: scripts not approved"
  for Start).
- **Auto-start** (`src/workspace/actions/tasks.rs`): `run_visible_setup_hooks`
  gains an `autostart: bool` argument. The task-create caller (after
  `Selection::Task` in task creation) and the task-restore caller
  (`finish_restore`) pass `true`; the plain worktree create and restore
  callers pass `false`; `trust_hooks_and_run` passes the value saved in the
  pending prompt. With `true`, the switched-on members with start scripts
  are collected; when none, nothing more happens. Otherwise:
  - The early return for "no setup scripts" starts them right away.
  - The tmux path writes the runner with
    `done_file = <data_dir>/tasks/<slug>/.setup-exit` (removed first) and
    records a pending auto-start `{ task_id, members, done_file }` in memory.
    The poll reads the file: `0` starts each member; anything else drops the
    pending entry with the "setup failed" note.
  - The typing failure, the no-tmux branch, and an approval skipped with
    Don't run drop the pending entry. The no-tmux branch is otherwise left as
    it is; Start is switched off there (`has_tmux` false, and always on
    Windows) with the note.
- `src/workspace/lifecycle.rs`: `EndPlan` carries the task's open records.
  `run_end` runs `task_env::run_stop` for each first, then teardown, then git.
  A failure is pushed to `errors` as "environment <name> left running" and
  the record is saved with `last_stop_error`. The UI half kills the
  Start-tab sessions with the rest of the task's tabs and drops any pending
  auto-start for the task. Archive and remove take the same path.
- `src/workspace/prefs.rs`: `ToolTab::Environment`. Persisted the way
  `ToolTab::Device` is: written to disk as `tool_tab: "review"` plus
  `env_tab: true`, folded back by `sanitized`, so builds older than the
  lenient reader still open (on Review) instead of resetting every pref.
- `src/workspace/ui/rail.rs`: `Environment` in `TOOLS` after Ports, its
  title, icon (`icons/oo/environment.svg`, a new asset registered in
  `src/app_assets.rs`), rail id `tool-rail-environment`, the badge and
  `tool_tip` text.
- `src/workspace/ui/tool_panel.rs`: dispatch `ToolTab::Environment` to
  `render_environment_panel`.
- `src/workspace/ui/environment_panel.rs` (new): the rows, the "No start
  script" line with Edit scripts, the expanded output, and the Left running
  group.
- `src/workspace/ui/center.rs` (`render_hooks_bar`): Start and Stop chips
  after Teardown, the **Start with the task** toggle while the Start phase
  is open, and the Clear tooltip reworded to "Remove this project's scripts".
- `src/workspace/actions/hooks_edit.rs`: opens the new phases through
  `ensure_hook_script`.
- `src/workspace/ui/sidebar.rs` (`render_task_row`): the dot.
- Records whose task is gone are kept until they close; a closed record whose
  task is gone is deleted with its folder.
- `src/ports.rs` and `src/workspace/ui/ports_panel.rs` are unchanged.

### Files touched

- `Cargo.toml` (workspace member), `crates/task-env/**` (new)
- `crates/worktrees/src/hooks.rs`
- `crates/harness-app/Cargo.toml`, `crates/harness-app/icons/environment.svg`
  (new), `src/app_assets.rs`, `src/workspace.rs` (fields, `HookTrustPrompt`),
  `src/workspace/environments.rs` (new), `src/workspace/lifecycle.rs`,
  `src/workspace/prefs.rs`, `src/workspace/actions/tasks.rs`,
  `src/workspace/actions/hooks_edit.rs`, `src/workspace/ui/rail.rs`,
  `src/workspace/ui/tool_panel.rs`, `src/workspace/ui/environment_panel.rs`
  (new), `src/workspace/ui/center.rs`, `src/workspace/ui/dialogs.rs`,
  `src/workspace/ui/sidebar.rs`, `src/tmux.rs` (a `new_session_detached`
  helper if none fits)
- `CHANGELOG.md` (Unreleased, Added)

## Decisions

Decided by the owner (answers to the ticket's open questions):

1. **Start on demand or with the task.** On demand, plus a per-project
   "start with the task" switch, both in M1.
2. **The running rule.** The environment is running exactly while its start
   script runs in the foreground in the Start tab.
3. **Redeploy.** Ends the start script and runs it again without running
   stop, keeping the record and its `id` across the restart.
4. **Several repos.** One environment per member whose project has a start
   script, each with its own port and Start tab.
5. **Placement.** A separate Environment tool tab, replacing the ticket's
   section at the top of the Ports tab. The sidebar mark stays.
6. **Stale.** The script reports `stale=1`; `stale=0` or a Redeploy clears
   it. App-side detection waits for the first snapshot backend in
   milestone 3.

Assumptions made in this spec (not decided by the owner):

- The spec lives in `docs/superpowers/specs/`, as the plan and the repo do,
  not `docs/specs/`.
- One pull request (the plan: each milestone is its own design, plan and PR).
- The switch is stored in `<data_dir>/environments/settings.json`, not the
  hooks TOML or `prefs.json` (reasons under `settings.rs`), and is toggled
  from the scripts editor's bar on the Start phase.
- Auto-start runs on task creation and task restore, after setup succeeds or
  when there is no setup; never on selection, relaunch or plain worktrees. A
  pending auto-start lives in memory and is lost if the app quits before
  setup finishes.
- Setup completion is read from a done file the setup runner writes, the
  only new signal the visible runner needs.
- Approval from Start uses the same prompt, reworded for start, and
  approving continues with Start instead of setup.
- The Environment tool tab sits after Ports on the rail, holds the "Left
  running from removed tasks" list for every selection, and its rail badge
  makes that list findable. It persists in prefs like the Device tab.
- The terminal tab running start is titled `Environment`, like the tool tab.
- Failed vs Left running: Failed only when start exited non-zero and reported
  no `id`; exit 0 without `gone=1`, no exit status at all or a reported `id`
  give Left running. Both keep the record open, so archive still runs stop.
- Stop timeout 120 s. Port range 41000 to 41999. Name format and 48 character
  cap as above.
- A reserved port in use warns and does not block Start.
- Start without a stop script is allowed.
- Show output falls back to the last 40 lines of the logs when the Start tab
  is gone, rather than opening a file.
- Dismiss on a Left running entry exists, behind a confirmation, so the list
  can be cleared after the user removed the backend by hand.
- An older build dropping `[start]` and `[stop]` from a hooks TOML it saves is
  accepted for M1.
- Environments on plain project worktrees are out of M1.
- App text: "Environments need tmux", "port N is in use by another program",
  "environment <name> left running", "Left running from removed tasks",
  "environment not started: setup failed", "start skipped: scripts not
  approved", "Start with the task", "No start script: …", "Edit scripts",
  "Environments belong to tasks".

## Validation

Done when, in an isolated scratch app (never the running Dev app):

- [ ] A start script that serves a folder on `HARNESS_ENV_PORT` gives two tasks a working link each at the same time.
- [ ] Redeploy restarts one of them.
- [ ] Quitting and reopening the app shows both still running.
- [ ] Archiving a task stops its environment.
- [ ] A stop script that fails puts the environment in Left running.
- [ ] A start script that fails after reporting an `id` shows Left running, not Stopped.
- [ ] After the tmux server is killed (standing in for a reboot), both environments show Left running, and Stop closes them.

The owner's answers:

- [ ] The environment shows in an Environment tool tab on the tools rail, with the rows, actions and badge described above; the Ports tab has no environment section and still attributes the environment's listener to its task.
- [ ] With "Start with the task" on, creating a task whose setup succeeds starts its environment after setup; with setup failing, nothing starts and the note says so; with no setup scripts, it starts right away; with Don't run on the approval prompt, nothing starts.
- [ ] With the switch off, creating a task starts nothing.
- [ ] Restoring an archived task with the switch on starts its environment after setup.
- [ ] Toggling the switch does not ask for approval again.
- [ ] A task with two repos that both have start scripts shows two rows, two ports and two Start tabs.
- [ ] Redeploy keeps the reported `id` and clears `stale`.

Also:

- [ ] Start with unapproved start or stop scripts shows the start-worded approval prompt and runs nothing; Trust and start starts the environment without re-running setup.
- [ ] Removing a task whose stop fails still removes the task; the entry shows under "Left running from removed tasks" in the Environment tool tab with any selection, with its `id` and stop output, and Retry with a now-passing stop closes it.
- [ ] Editing or clearing the project's stop script after Start does not change what Stop runs.
- [ ] A project that had approved setup or teardown scripts before this change is not asked to approve again.
- [ ] Choosing the Environment tool tab survives a relaunch, and a prefs file written with it open is still read by a build without it (round-trip tests beside the Device ones in `diff_rows.rs`).
- [ ] Without tmux, Start is disabled with the note, and the switch starts nothing.
- [ ] Unit tests in `crates/task-env` for the name, port reservation (stable per name, skips taken and busy ports), report parsing (each key, last key wins, junk lines, `carry_over`), every state rule row and `worst`, the auto-start rule (each outcome row) and `parse_setup_exit`, the settings file, the stop-script copy (byte for byte, survives the source being edited or deleted, none when absent), the runner body, the store's atomic save and its transactions (two instances from one snapshot, a removal a stale instance does not undo), the settings lock and the gate.
- [ ] Unit tests in `crates/worktrees` for the start and stop phases: load, approval covering them, unchanged fingerprint without them, `ensure_hook_script` and `classify_hook_script`, and the setup runner writing its done file only when asked.
- [ ] `cargo test` passes in the repo root and, separately, in `crates/harness-app`.
- [ ] `crates/task-env` builds for Windows (`cargo clippy --target x86_64-pc-windows-gnu -p task-env` from the Mac, or CI).
- [ ] No `cargo fmt` run in `crates/harness-app`.
- [ ] App text has no em-dashes and no Oxford commas.
- [ ] `CHANGELOG.md` has an Unreleased line under Added.
