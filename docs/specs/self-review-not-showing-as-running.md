# Show a running factory stage as running in the Tasks sidebar

## Problem

The requester: "Self review isn't showing as running in the left side nav
bar. Fix it." (screenshot taken 2026-12-05 11:43:43).

In the screenshot, task OO-7 (factory run `run-1796477175-item-04`, item 4
of a split idea) is selected. The Factory view says **Running ·
self_review · 7m** and **PIPELINE · 5 OF 13**. The task's sidebar row
disagrees in three ways:

1. It shows **no RUNNING pill**. OO-3 and monitor-ci-funkyness-fix, whose
   agents are mid-turn, do.
2. Its progress reads **4/4 · 4/13**, the count from when the run was at
   `implement`, not 5/13.
3. The run bar reads **Factory: implement running (another openOrchestra
   instance is running it)**, a stage the run had already left.

Triage found three causes that add up (code under
`crates/harness-app/src/workspace/`):

- **The pill follows only the agent's hook state.** `member_badges`
  (`ui/sidebar.rs`) ends with `agent_pill_opt(self.agent_look(path))`.
  `agent_look` (`state/alerts.rs`) is the conductor's look over the
  worktree's agent status records. It never asks the factory run. At
  11:43 the self_review agent had written its result (done, pass) and gone
  idle (11:41), so its look was `Rest` and the row showed nothing, though
  the run was still `Running { stage: "self_review" }`.
- **A run this instance loaded without its lease is a frozen snapshot.**
  `FactoryState::load` and `factory_load_run` (`factory.rs`) try the lease
  once. Without it, `adopt_run` keeps the run as read at load and nothing
  reads it again: `ticks()` only takes held runs. The row's chips
  (`factory_task_chips`), its item count (`factory_task_item`) and the run
  bar (`factory_bar_text`) all read that copy. The Factory view's pipeline
  is right because the board (`factory_load.rs`) is re-read from disk
  every 5 s while the view is open.
- **Nothing retakes the lease when its holder goes.** The lease is a
  `flock` on `run.lock`, freed when the holding process exits. A run loaded
  unheld stays unheld for the life of this process: `factory_load_run`
  and `factory_ensure_run` return early for a run that is already loaded.
  From about 11:40 to 11:45 nobody consumed self_review's result. When
  the Dev app was relaunched at 11:45, it took the lease and moved the run
  on to verify at once.

The requester wants the row to tell the truth about a factory run that is
working, as the Factory view does.

## Behavior

### The row's pill (all tasks with a factory run)

On a single-repo task's row, the pill at the end of the second line is
chosen in this order (first match wins):

1. The row's worktree is being archived or deleted: the grey busy pill
   (unchanged).
2. The task's agent is missing: the STOPPED pill or ring (unchanged).
3. The agent's look is not at rest (WAITING, asking, or RUNNING with
   what it is doing): that pill (unchanged).
4. **New:** the task's newest factory run is running a stage
   (`RunState::Running` and not `paused`): the **RUNNING** pill, accent
   colored, with the plain spinner (`Look::Working(None)`).
5. Otherwise no pill (unchanged).

So the screenshot's moment (stage `Running`, its agent idle with its
result written and not yet consumed) shows **RUNNING**. The row reads
RUNNING for as long as the Factory view says Running, including:

- between the agent's turns (idle after a nudge or before the next one);
- while a stage prepares its branch before launch;
- during foreman stages with no agent tab (`create_pr`, `sync_base`,
  `monitor_ci`'s CI watch);
- when the stage agent works in a tab this instance did not open (another
  instance opened it).

It does **not** show the factory RUNNING pill when the run is:

- `paused` (the Factory view says Paused);
- `Limited` (waiting out a usage limit, which the stage count's tooltip
  says);
- `AwaitingApproval`, `NeedsYou`, `Failed`, `Completed`, `Split` or
  stopped. The progress line and the agent look say those, as today.

A task with several repos (multi-member) has no factory run, so its rows
are unchanged. The legacy Projects panel's worktree rows
(`ui/sidebar/projects.rs`) and the coordinator row are unchanged too:
factory runs live on tasks.

### A run another instance drives stays current here

When this instance has loaded a run but does not hold its lease, it re-reads
that run from disk every 5 seconds. Within about 5 seconds of the holder
saving a change, this instance's row shows the new stage, its chips and
count (`5/13`), the pill rule above, and a run bar naming the stage the run
is really in. This works whether or not the Factory view is open.

The refresh also picks up runs the holder adds to a loaded chain: when the
holder splits an idea or starts its next item, the new runs appear here
unheld, and the row moves to the item the chain is on (`4/4` stays right).

A run deleted from disk (its `run.json` gone) is dropped from this
instance.

This instance does not alert, note, play a sound or retitle tabs for
changes it only reads. The holder does those. The refresh never writes the
run.

### An orphaned run is taken over

When the refresh finds that the lease of an unheld, loaded run is free (its
holder quit, crashed or let go of the run), this instance takes the lease
and drives the run from then on, exactly as if it had been started now and
found the run on disk:

- It re-reads the whole chain (the idea and its items) from disk and adopts
  each run with its lease, as `factory_load_run` does.
- A stage whose result is already written (the screenshot's case) is
  consumed on the next tick, and the run moves on.
- A stage interrupted before it got its tab parks for Retry and is
  announced, as startup does (`factory_parked`).
- The run bar loses the "(another openOrchestra instance is running it)"
  suffix and gets its buttons.

**Not while its agent is alive in a tab this instance does not have.** The
tick parks a `Running` stage whose tab is not open here
(`tick_decision`: `!tab_open` gives `Park(StallCause::TabClosed)`), and
`factory_tab_open` only knows this instance's panes and its loaded
`panes_state`. A stage the old holder launched is usually in neither
(tab 1302 was in neither). Taking it over mid-turn would park a working
run, and a Retry would then start a second agent in the same worktree
beside the live one. So a `Running` stage with a tab is taken over only
when one of these holds:

- its result file has content (the tick applies it before looking at the
  tab);
- its tab is open here (`factory_tab_open(member_key, tab_id)`);
- its tmux session is gone (`tmux::session_exists` on
  `tmux::session_name(..)` for that tab returns `Some(false)`): nothing can
  finish the stage, and parking it as tab closed is right, as a restart
  would do today.

Otherwise the run stays unheld and refreshed, still shows RUNNING, and the
check runs again on the next refresh, so the run is taken over once the
agent writes its result. A `Running` stage with no tab (a foreman stage or
CI watch) and every non-running state are taken over at once, as startup
would. When `session_exists` cannot tell (`None`: tmux timed out), wait for
the next refresh.

Runs whose task is archived or missing in this instance's task store are not
taken over.

## Approach

All paths are under `crates/harness-app/src/workspace/`.

### 1. The pill (`ui/sidebar.rs`, `factory.rs`)

- Add `factory_task_running(&self, task_id) -> bool` next to
  `factory_task_limited` in `factory.rs`: the newest run
  (`factory_newest_run_id`) is `RunState::Running { .. }` and not
  `run.paused`.
- In `member_badges`, before the final `None => agent_pill_opt(hx, agent,
  now)` arm, use the agent look when it is not `Look::Rest`. Otherwise,
  when `factory_task_running(&task.id)`, use
  `agent_pill(hx, Look::Working(None), now)`. Put the choice in a small pure
  function, for example `row_look(agent: Look, factory_running: bool) ->
  Look`, so it can be unit tested.

### 2. Refreshing unheld runs (`factory.rs`, new or existing helper module)

- Add an in-flight guard and a last-refresh `Instant` to `FactoryState`.
- In `factory_tick` (once a second), at most every `UNHELD_REFRESH = 5 s`
  and only when some loaded run is unheld, collect for each such run its
  runs dir, id and chain root, and start a background read
  (`cx.background_spawn`), as the board load does:
  - `::factory::load_runs(runs_dir)` for each distinct runs dir;
  - for each unheld run, whether its lease is free
    (`::factory::run_locked_elsewhere` under `factory_load::lease_gate()`,
    which is false when the lock is free);
  - the blueprint snapshot of any run whose snapshot this instance does not
    have yet.
- On landing, on the UI thread, for each unheld loaded run (skip any that
  became held meanwhile):
  - replace `live.run` with the run read from disk when it differs; never
    save it;
  - insert chain runs read from disk that are not loaded yet, unheld
    (`adopt_run` with `lease: None`);
  - drop a run whose `run.json` is gone;
  - then run the takeover (section 3) for each run whose lease was free.
- When any run of a worktree changed, call `refresh_agent_status` for that
  worktree: `agent_status` is a cache, and `factory_finished_tab` (which
  it leaves out) now answers from the refreshed runs.
- `cx.notify()` when anything changed, so the sidebar and bar repaint.

The refresh is driven by the tick, not by `ensure_factory_refresh`, which
only runs while the Factory page or tab is on screen. The sidebar is always
on screen.

### 3. Takeover (`factory.rs`)

- Add `factory_take_over(&mut self, run_id, cx)`. Like `factory_load_run`,
  but for a run that is already loaded unheld:
  - return if the task is missing or archived;
  - return (try again next refresh) if the run's current stage is
    `Running` with a `tab_id`, its result file is empty, its tab is not
    open here and its tmux session is not known to be gone (see Behavior).
    The tmux check runs on the background read, not the UI thread;
  - `lease_run` the run (through the gated wrapper). `Ok(None)`: another
    instance got it first, stay unheld;
  - re-read the runs dir and, for each run of the chain (`chain_root`),
    remove the unheld `LiveRun`, then `lease_run` it and `adopt_run` it
    from disk with its lease. Keep runs this instance already holds as
    they are;
  - collect `adopt_run`'s parked flags and call `factory_parked` for each;
  - `log::info!` that the run was taken over, then
    `reload_factory_board` and `refresh_agent_status` for the worktree.
- Share the chain-adopt loop with `factory_load_run` instead of copying it.

### Readers of `factory.runs` that see fresher data

`factory_newest_run_id`, `factory_task_chips`, `factory_task_item`,
`factory_task_limited`, `other_chain_active`, `finished_tab` /
`factory_finished_tab` and the sidebar's `loud_stop` now see the holder's
current state instead of the load-time copy. That is the intent: each one
answers "what is this run doing". `driven_runs`, `awake_wanted`, `ticks`
and every action keep their `held()` filters, so this instance still never
drives, saves or keeps the Mac awake for a run it does not hold.

## Decisions

- **The pill follows the run as well as the agent** (assumption; the
  requester asked for "running", not for a rule). A `Running` stage shows
  RUNNING even while its agent is idle, because the Factory view says
  Running and the factory is working: it is about to read the result,
  nudge, or launch. An agent that waits on you still wins (WAITING), since
  that is the state worth a glance.
- **Same RUNNING pill, plain spinner** (assumption). No new
  "FACTORY" pill: the progress bar under the row already says it is a
  factory run, and one word for "working" keeps the sidebar quiet.
- **Foreman stages and CI watches show RUNNING** (assumption). The run is
  `Running` and the Factory view says so. A long CI watch therefore keeps
  the row RUNNING for its duration.
- **Paused and limited runs do not show the factory pill** (assumption),
  matching what the Factory view says for them.
- **Unheld runs refresh every 5 s, from the tick, off the UI thread**
  (assumption). 5 s matches `BOARD_REFRESH`. Reading one small
  `run.json` per unheld run every 5 s is cheap; it only runs while some run
  is unheld.
- **The watching instance stays silent** (assumption). It does not alert,
  note or play sounds for changes it reads; the holder does. Otherwise the
  user would be notified twice when both apps run.
- **An instance takes over an orphaned run** (assumption, listed in
  `open_questions`). It is what a restart does today, and without it a run
  whose holder quit is stuck until the user restarts the app (the
  screenshot's 11:40 to 11:45 gap). If the requester answers no, drop
  section 3 and its validation items. The refresh then still keeps the row
  and bar current, and the bar keeps its "another instance" suffix.
  Trade-off with Dev and release both open: once both builds have this
  change, quitting one hands its runs to the other within about 5 s, and
  the relaunched one then shows them as driven elsewhere. Runs keep going
  instead of stalling, but which app drives them follows who stayed open.
- **No mid-turn takeover** (assumption). A stage whose agent is still
  alive in a tab this instance does not have is left to finish; this
  instance takes over once its result is written or its tmux session is
  gone. Taking it over earlier parks the working run as tab closed.
- **Stage tabs another instance opened are not adopted into this
  instance's pane** (assumption, listed in `open_questions`). The pill
  rule covers the row without it, and the factory already reads a stage's
  screen from its tmux session when its pane set is not built.
- **Runs of a task this instance has no run loaded for are out of scope.**
  The refresh covers loaded runs and their chains. A run another instance
  starts on a task with no run loaded here shows up after a restart or
  when the user acts on it, as today.

## Validation

- [ ] The screenshot's state, reproduced in a unit test: newest run
      `Running { stage: "self_review" }`, not paused, agent look `Rest`.
      The row's look is `Look::Working(None)`, and the row renders the
      RUNNING pill.
- [ ] `row_look` table test. Agent `Waiting`/`Asking` with the factory
      running gives the agent's look. Agent `Working(Some(..))` keeps its
      own glyph. Agent `Rest` with the factory running gives
      `Working(None)`. Agent `Rest` with no factory run, or a paused,
      limited, awaiting-approval, needs-you, failed or completed run,
      gives `Rest`.
- [ ] Archiving or deleting still shows the busy pill, and a missing agent
      still shows STOPPED or the ring, whatever the run's state.
- [ ] Unit test: a run loaded unheld (another lease held in the test, as in
      `only_this_instances_listed_runs_hold_an_agent`) is changed and saved
      on disk by the "holder". After a refresh lands, `live.run` equals
      the disk copy, `factory_task_chips` and `chip_progress` give the new
      count, `factory_bar_text` names the new stage, and nothing was saved
      by this instance.
- [ ] Unit test: the holder adds item 5 to a loaded chain; after a refresh,
      item 5 is loaded unheld and `factory_newest_run_id` returns it.
- [ ] Unit test: a loaded unheld run whose `run.json` is deleted is dropped
      by the refresh.
- [ ] Unit test (takeover): the holder's lease is dropped while its run is
      `Running` with the stage's `result.json` written. After a refresh,
      this instance holds the run (`factory_run_held`), and the next tick
      consumes the result and moves the run to its next stage.
- [ ] Unit test (takeover): a lease that another holder still has is not
      taken, and the run stays unheld and is not saved.
- [ ] Unit test (takeover guard, as a pure decision function): a free
      lease on a `Running` stage with a tab, an empty result, the tab not
      open here and its tmux session alive or unknown is **not** taken
      over. The same with the result written, the tab open here, or the
      session gone **is** taken over. A foreman stage and a non-running
      state are taken over.
- [ ] After a refresh changes a run, the worktree's `agent_status` is
      recounted (`refresh_agent_status`).
- [ ] A run of an archived task is never taken over.
- [ ] No refresh work is started when every loaded run is held, and at most
      one refresh is in flight.
- [ ] Manual check, in an isolated scratch app per the repo's notes (never
      the user's running Dev app): start a factory run in instance A, open
      instance B on the same data. B's row shows RUNNING and follows A's
      stage changes within about 5 s. Quit A while a stage's agent works:
      B keeps showing RUNNING, does not park the run, and takes it over
      within about 5 s of the agent writing its result (the suffix goes,
      the run moves on). No second agent is started in the worktree.
- [ ] Any new app text has no em-dashes and no Oxford commas.
- [ ] A `CHANGELOG.md` Unreleased line describes the fix.
- [ ] `cargo clippy` and `cargo test`, run from `crates/harness-app`
      (the root workspace skips it), pass.
