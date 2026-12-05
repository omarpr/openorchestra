# Task environments M1: the contract

Status: draft for owner review, 2026-12-05. Linear OO-1. Milestone 1 of
`docs/plans/2026-12-05-task-environments.md`.

Six product choices in this spec are the plan's proposals, not the owner's
decisions. They are marked **(open question N)** and listed under Decisions.
The rest of the spec is written as if the recommended answer is accepted; the
delta for each other answer is noted beside it.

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

## Behavior

### Scripts

- The scripts editor gains two phases beside setup and teardown: **start**
  and **stop**. Same editor, same storage (`<data_dir>/hooks/<repo>.toml`,
  scripts in `<data_dir>/hooks/<repo>/scripts/start.sh` and `stop.sh`), same
  approval step. Approval covers all four phases together, as it covers setup
  and teardown today.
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
  - `stale=1` the environment shows older code than the worktree (`stale=0`
    clears it). **(open question 6)**
  - `expires=` epoch seconds when the backend ends the environment.
  - `gone=1` nothing is left on the backend.

### Where it shows

**(open question 5)** Recommended: the plan's layout.

- **Environment section at the top of the task's Ports tab**, one row per
  environment (one per member repo with a start script, **open question 4**):

  ```
  Environment   ● Running   localhost:41207   expires in 5h
                [Open]  [Copy link]  [Redeploy]  [Stop]  [Show output]
  ```

  In a task with several environments each row starts with the repo name.
  The row shows the state, the link (or `id` when there is no link), the
  `note`, "stale" when reported and "expires in …" when `expires` is set.
  Buttons shown depend on the state (table below). A project with no start
  script shows nothing in the section. Without tmux or on Windows the section
  shows the Start button disabled with the note "Environments need tmux".
- **Left running from removed tasks**: when the global Left running list has
  entries whose task is gone, the Environment section of every task's Ports
  tab shows them under that heading, each with name, `id`, link, the stop
  output and **Retry**. **Dismiss** drops an entry without running anything,
  after a confirmation that names the `id`.
- **Sidebar mark**: a small dot on the task's sidebar row. Green: Running.
  Amber: Starting or Stopping. Red: Failed or Left running. No dot: Stopped or
  Ended. Several environments show the worst one (red over amber over green).
- **Environment tab**: the start script runs in the foreground in a terminal
  tab on the task titled "Environment" ("Environment: <repo>" in a task with
  several). After the script exits the tab stays with its output and a final
  line `=== start exited (status N) ===`; it closes on the next Start,
  Redeploy or Stop.

### States

**(open question 2)** Recommended: the environment is running while its start
script runs.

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

- **Start** (on demand, **open question 1**). Loads the project's hooks with
  `HooksConfig::load_trusted`. Unapproved scripts raise the same approval
  prompt setup raises, and nothing starts until approved. Opens a record (or
  reuses the open one), copies the approved stop script into it, reserves the
  port, then runs the start script in the Environment tab. Start on a record
  that is already open (Failed, Left running) keeps the record and its last
  `id`.
- **Stop**. Runs the record's stop copy off the UI thread (state Stopping),
  with output to the record's stop log. On success, or when the record has no
  stop copy, it ends the start script's tab and closes the record (Stopped).
  On failure or after 120 s it ends the tab, keeps the record open and marks
  it Left running with the stop output.
- **Redeploy** (**open question 3**). Ends the start script's tab and runs
  start again without running stop. The record stays open and keeps its `id`;
  the report file keeps only `id`, the other keys are dropped. Start scripts
  must therefore be safe to run against an environment that already exists.
- **Show output**. Focuses the Environment tab when it is live. Otherwise it
  expands the row to show the last 40 lines of the start log, or of the stop
  log after a stop.
- **Open** opens the link in the system browser. **Copy link** copies it.

### Edge cases

- **Quit and relaunch**: quitting does not stop environments. On launch the
  app reads the records, re-attaches each live Environment tab and resumes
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
- **Restore** of an archived task leaves its environments stopped.
- **The project's stop script was edited or cleared** after Start: Stop still
  runs the copy taken at Start.
- **Start with no stop script**: allowed. Stop then ends the tab and closes
  the record; the editor's start page says a stop script is needed for
  anything the start script creates outside the Mac.
- **Reserved port already in use** at Start: start runs anyway and the note
  says "port N is in use by another program". Redeploy does not warn, since
  the old server may still be releasing it.
- **`gone=1` while the start script still runs**: nothing changes until it
  exits; then the record closes as Ended.
- **`expires` in the past**: the row says "expired". States are unchanged:
  the start script's own loop is what notices the backend ended.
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
  Every row of the States table is a unit test.
- `record.rs`: `EnvRecord` and `EnvStore` at
  `<data_dir>/environments/environments.json`, written atomically (temp file
  plus rename), merged with the copy on disk before save the way
  `PanesState::merge_from` is, since the Dev and release apps share
  `<data_dir>`. Fields: `name`, `task_id`, `task_slug`, `task_name`, `repo`,
  `worktree`, `pane_key`, `tab_id`, `port`, `opened_at`, `open: bool`,
  `outcome` (`stopped` or `ended`, for a closed record), `has_stop_copy`,
  `last_report` (the last parsed report, so a gone task's row still has its
  `id` and link), `last_stop_error: Option<String>`. Plus the port map
  `name -> port`.
- `files.rs`: the per-environment folder `<data_dir>/environments/<name>/`:
  `report` (`HARNESS_ENV_FILE`), `state/` (`HARNESS_ENV_DIR`), `stop.sh` (the
  copy), `run.sh` (the runner), `runner.pid`, `exit`, `start.log`,
  `stop.log`. `copy_stop_script(src: Option<&Path>, dir)` copies the approved
  stop script byte for byte with mode 755 (or removes a stale copy when there
  is none). With several stop scripts listed in the phase, they are
  concatenated into one `stop.sh` in order, each run with `|| exit $?`.
- `runner.rs`: `format_runner(hook_env_map, env_vars, worktree, start_scripts)`
  returns the POSIX sh body of `run.sh`: write `$$` to `runner.pid`, remove
  `exit`, export every value (sorted), `cd` to the worktree, run each start
  script in order stopping at the first failure, write the status to `exit`,
  print `=== start exited (status N) ===`. `env_vars(record, dir)` returns the
  four `HARNESS_ENV_*` pairs.
- `stop.rs`: `run_stop(runner: &impl CommandRunner, record, dir, hook_env,
  timeout)`: runs `stop.sh` in the user's interactive login shell (as
  `run_in_login_shell` in `hooks.rs` does), cwd the worktree when it still
  exists, else the environment folder, with the same values as start. Output
  goes to `stop.log`. Returns ok or the error with the log tail. It depends
  on `worktrees` for `CommandRunner`, `HookEnv` and the login shell helper.

### `crates/worktrees/src/hooks.rs`

- `HookScriptPhase` gains `Start` and `Stop` (`start.sh`/`stop.sh`, labels
  `start`/`stop`). `canonical_rel`, `script_template` (a template that
  explains the report keys) and `classify_hook_script` cover all four.
- `HooksFile` gains `start` and `stop`, both
  `#[serde(default, skip_serializing_if = "HookPhase::is_empty")]` (a new
  helper), so a
  project without them writes the same TOML as today and its existing
  approval stays valid. `HooksConfig` gains `start` and `stop`; `load` reads
  them from both layers like setup.
- `load_trusted`: the empty check, the `Untrusted.scripts` list, and
  `fingerprint` include start and stop after setup and teardown. For a
  project with no start or stop scripts the fingerprint input is unchanged,
  so existing approvals hold (a test pins this). `HookTrust::trust` and
  `is_trusted` build the same four-phase config.
- `ensure_hook_script` and `clear_hooks` handle the new phases.
- `teardown_hooks` in `lifecycle.rs` keeps its skip rule; it never applies to
  stop, which runs from the record.

### App (`crates/harness-app`)

- `src/workspace/environments.rs` (new): Start, Stop, Redeploy, Show output,
  Open, Copy link, Retry, Dismiss; the poll that refreshes states; the
  launch-time pickup. Owns the `EnvStore` and the watcher.
- **Starting the tab**: create the tmux session headless first:
  `tmux new-session -d -s <session> -c <worktree> <login shell> -c 'sh run.sh'`
  with `set-option remain-on-exit on`, and `pipe-pane -o 'cat >> start.log'`.
  `<session>` is `tmux::session_name(pane_key, tab_id)` with a fresh tab id
  from `PanesState::next_tab_id`, so the Ports tab attributes the server's
  listener to the task (`ports::in_scope` needs `<prefix><digits>`). Then add
  a terminal tab with that id titled Environment; the existing reattach path
  (live session, `attach_only`) attaches it. The record stores `pane_key` and
  `tab_id`.
- **Runner alive**: session live (`tmux::try_live_sessions`) and the pid in
  `runner.pid` alive (`kill -0`) and no `exit` file. `try_live_sessions`
  returning `None` (no server) counts as not alive.
- **Watching**: a `notify` watcher on `<data_dir>/environments/`, recursive,
  in the same shape as `status-watch` (watch the directory so rename writes
  are seen), feeding a channel drained on the workspace tick. Plus a 2 s poll
  while any record is open, for runner liveness and the port check
  (`TcpStream::connect_timeout` to `127.0.0.1:<port>`, 200 ms, only while
  Starting). The poll runs off the UI thread.
- **Ending a tab** (Stop, Redeploy): `tmux::kill_session`, then remove the
  tab from the pane.
- `src/workspace/lifecycle.rs`: `EndPlan` carries the task's open records.
  `run_end` runs `task_env::run_stop` for each first, then teardown, then git.
  A failure is pushed to `errors` as "environment <name> left running" and
  the record is saved with `last_stop_error`. The UI half kills the
  environment sessions with the rest of the task's tabs. Archive and remove
  take the same path.
- `src/workspace/actions/tasks.rs`: no start on task creation in M1 (open
  question 1). The `!self.has_tmux` branch is left as it is; Start is
  switched off there instead (`has_tmux` false, and always on Windows).
- `src/workspace/actions/hooks_edit.rs`: the scripts editor lists Start and
  Stop below Setup and Teardown and opens their files through
  `ensure_hook_script`.
- `src/workspace/ui/ports_panel.rs`: the Environment section and the Left
  running group at the top of the Ports tab. `src/ports.rs` only if the
  section needs a pure helper.
- `src/workspace/ui/sidebar.rs` (`render_task_row`): the dot.
- Records whose task is gone are kept until they close; a closed record whose
  task is gone is deleted with its folder.

### Files touched

- `Cargo.toml` (workspace member), `crates/task-env/**` (new)
- `crates/worktrees/src/hooks.rs`
- `crates/harness-app/Cargo.toml`, `crates/harness-app/src/workspace.rs`
  (fields), `src/workspace/environments.rs` (new),
  `src/workspace/lifecycle.rs`, `src/workspace/actions/hooks_edit.rs`,
  `src/workspace/ui/ports_panel.rs`, `src/workspace/ui/sidebar.rs`,
  `src/tmux.rs` (a `new_session_detached` helper if none fits)
- `CHANGELOG.md` (Unreleased, Added)

## Decisions

Owner's open questions (the ticket says ask, do not decide). The spec follows
the recommendation for each until the owner answers.

1. **Start on demand or with the task. (open question 1)** Assumption: on
   demand only. The plan's per-project "start with the task" switch is left
   to a later milestone: it needs setup to report when it finished, which the
   visible setup runner does not do today, and no Done-when item needs it.
2. **Running while the start script runs. (open question 2)** Assumption: yes,
   the plan's rule. Every state above derives from it.
3. **Redeploy re-runs start without stop. (open question 3)** Assumption: yes,
   keeping `id` across the restart.
4. **One environment per member repo. (open question 4)** Assumption: yes, each
   member whose project has a start script, each with its own port and tab.
5. **Placement and look. (open question 5)** Assumption: top of the Ports tab
   as drawn in the plan, the sidebar dot, and the Left running list shown in
   every task's Ports tab.
6. **Stale for snapshot backends. (open question 6)** Assumption: script
   reported only (`stale=1`, cleared by `stale=0` or a Redeploy). The
   app-side alternative (script declares `snapshot=1`, app marks stale when
   the worktree changes after the last start) waits for the first snapshot
   backend in milestone 3. `diff_watch.rs` only watches the selected root and
   `git_watch.rs` only watches `.git`, so it needs a new watcher.

Assumptions made in this spec (not among the ticket's questions):

- The spec lives in `docs/superpowers/specs/`, as the plan and the repo do,
  not `docs/specs/`.
- One pull request (the plan: each milestone is its own design, plan and PR).
- Failed vs Left running: Failed only when start exited non-zero and reported
  no `id`; exit 0 without `gone=1`, no exit status at all or a reported `id`
  give Left running. Both keep the record open, so archive still runs stop.
- Stop timeout 120 s. Port range 41000 to 41999. Name format and 48 character
  cap as above.
- A reserved port in use warns and does not block Start.
- Start without a stop script is allowed.
- Start and stop may also come from the legacy in-repo hooks file, under the
  same approval.
- Show output falls back to the last 40 lines of the logs when the tab is
  gone, rather than opening a file.
- Dismiss on a Left running entry exists, behind a confirmation, so the list
  can be cleared after the user removed the backend by hand.
- Environments on plain project worktrees are out of M1.
- App text: "Environments need tmux", "port N is in use by another program",
  "environment <name> left running", "Left running from removed tasks".

## Validation

Done when, in an isolated scratch app (never the running Dev app):

- [ ] A start script that serves a folder on `HARNESS_ENV_PORT` gives two tasks a working link each at the same time.
- [ ] Redeploy restarts one of them.
- [ ] Quitting and reopening the app shows both still running.
- [ ] Archiving a task stops its environment.
- [ ] A stop script that fails puts the environment in Left running.
- [ ] A start script that fails after reporting an `id` shows Left running, not Stopped.
- [ ] After the tmux server is killed (standing in for a reboot), both environments show Left running, and Stop closes them.

Also:

- [ ] Removing a task whose stop fails still removes the task; the entry shows under "Left running from removed tasks" with its `id` and stop output, and Retry with a now-passing stop closes it.
- [ ] Editing or clearing the project's stop script after Start does not change what Stop runs.
- [ ] Start with unapproved start or stop scripts shows the approval prompt and runs nothing.
- [ ] A project that had approved setup or teardown scripts before this change is not asked to approve again.
- [ ] The Ports tab attributes the environment's listener to its task.
- [ ] Without tmux, Start is disabled with the note.
- [ ] Unit tests in `crates/task-env` for the name, port reservation (stable per name, skips taken and busy ports), report parsing (each key, last key wins, junk lines, `carry_over`), every state rule row, the stop-script copy (byte for byte, survives the source being edited or deleted, none when absent), the runner body, and the store's atomic save and merge.
- [ ] Unit tests in `crates/worktrees` for the start and stop phases: load, approval covering them, unchanged fingerprint without them, `ensure_hook_script` and `classify_hook_script`.
- [ ] `cargo test` passes in the repo root and, separately, in `crates/harness-app`.
- [ ] `crates/task-env` builds for Windows (`cargo clippy --target x86_64-pc-windows-gnu -p task-env` from the Mac, or CI).
- [ ] No `cargo fmt` run in `crates/harness-app`.
- [ ] App text has no em-dashes and no Oxford commas.
- [ ] `CHANGELOG.md` has an Unreleased line under Added.
