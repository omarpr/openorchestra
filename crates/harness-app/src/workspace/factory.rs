//! The software factory's stage runner: a run moves through a blueprint's
//! stages, each one an agent tab in the task's single worktree. The run
//! state machine lives in the headless `factory` crate; this module opens
//! the tabs, polls each stage's result file once a second, nudges an agent
//! that stopped without writing one, and persists every change.

use super::*;

use ::factory::{
    Blueprint, ForemanJob, ResultProbe, ReviewAnswer, Run, RunState, StallCause, Step,
};
use super::factory_ci::{
    CI_LOGS_TIMEOUT, CI_POLL, CI_READ_TIMEOUT, CiDecision, NO_CI_STACKED_NOTE, ci_failures_text,
    PR_MERGED_NOTE, base_workflows, touches_workflows, ci_logs_timed_out, ci_outputs, ci_read, merged_outputs,
    no_ci_stacked_outputs, pr_merged, pr_stacked, stacked_decision,
};
use super::factory_board::{
    AgentWatch, ItemBranch, RestackItem, RestackOnto, RestackStep, RowMarkDone, attempt_tab_finished, awaits_plan_review,
    has_open_questions, plan_choice_text, restack_plan, stage_tab_title,
};
use super::factory_link::{GitLink, Linked};
use super::factory_screen::{
    LIMIT_NO_RESET_WAIT, LIMIT_READ_WAIT, LIMIT_SLACK, QUIET_AFTER, ResetScreen, ScreenRead,
    ScreenWatch, StopCause, StopKind, UNKNOWN_WAIT_PARK, UNREPORTED_READ_AFTER, WAITING_SETTLE,
    limit_note, login_note, permission_note, prompt_line, reset_screen, screen_cause_since,
    screen_counts, type_failed_note, unknown_note,
};
use super::factory_queue::{cap_full, free_slots, held_agents, limit_continues, queue_next, CapRun};
use forge::Forge;
use futures::future::Either;
use std::collections::BTreeMap;
use std::time::Instant;

/// How long a stage's agent may sit idle with no result before it is nudged
/// (and, after one nudge, before the run is parked).
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(45);

/// How long a stage's agent may go without reporting any state after its tab
/// opened (a folder-trust prompt, a CLI that never started) before the run is
/// parked.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a run reloaded at startup waits for its stage agent's record
/// (status files are read when watching starts) before taking it as exited.
const RELOAD_GRACE: Duration = Duration::from_secs(30);

/// How long after a run ends its stage tabs' "agent finished" alerts stay
/// muted: an answer-only run completes mid-turn, and the turn ends after.
const FINISHED_ALERT_GRACE: Duration = Duration::from_secs(120);

/// Live factory runs, and the workflows a new run can follow.
pub(crate) struct FactoryState {
    /// The built-ins and the user's, as [`load_workflows`] lists them.
    pub(crate) workflows: Vec<Blueprint>,
    /// Keyed by run id. Finished runs stay for the session, so the task's
    /// run bar can still show them and a failed run can be retried.
    runs: HashMap<String, LiveRun>,
    /// Runs [`FactoryState::load`] parked as interrupted, before the
    /// workspace could tell the user; drained once it is built.
    parked_on_load: Vec<String>,
    /// Queued runs are being started ([`HarnessWorkspace::factory_drain_queue`]):
    /// a step applied meanwhile leaves the queue to that loop.
    draining: bool,
    /// Tasks whose worktree a Restack is rebasing, by id: none of their
    /// runs launches meanwhile; each waits in the queue until it is done.
    restacking: std::collections::HashSet<String>,
    /// Held runs whose PR a **Mark ready** is taking out of draft, by id:
    /// until it returns, none of their held actions runs again.
    marking_ready: std::collections::HashSet<String>,
    /// App jobs on a task's worktree that have not returned (a branch being
    /// prepared, a `sync_base`), whatever became of their run: Restack
    /// waits for them.
    worktree_jobs: WorktreeJobs,
    /// When the app started (epoch seconds): the morning summary's "since"
    /// until the Factory view has been open and closed once.
    pub(crate) started_at: u64,
    /// Whether the factory last asked to keep this Mac awake, so the
    /// holder is only told when that changes.
    awake: bool,
    /// The verification skill each run asks the owner to approve, by run
    /// id: up front while it is under way ([`early_skill_review`]), or the
    /// one its verify stage is held for. Live state, never saved: worked
    /// out again on every board read, which follows every save of a run
    /// (so a run's start, an item's start), and covers the runs this
    /// instance did not start.
    pub(crate) skill_asks: HashMap<String, SkillAsk>,
    /// The skills approved since the board reads in flight began, as
    /// `(repo key, source, fingerprint)`: such a read drops their asks
    /// rather than bring the card back until the next read. Cleared once a
    /// read lands with none left in flight.
    pub(crate) skills_approved: std::collections::HashSet<(String, String, String)>,
    /// When the last read of the runs another instance drives started
    /// ([`HarnessWorkspace::factory_refresh_unheld`]).
    unheld_read_at: Option<Instant>,
    /// That read has not landed yet.
    unheld_reading: bool,
}

/// The app jobs in flight on each task's worktree, by task id: counted, as
/// a Stop and Retry can start a second before the first returns.
#[derive(Debug, Default)]
pub(crate) struct WorktreeJobs(HashMap<String, usize>);

impl WorktreeJobs {
    /// A job on task `task_id`'s worktree started.
    pub(crate) fn begin(&mut self, task_id: &str) {
        *self.0.entry(task_id.to_string()).or_default() += 1;
    }

    /// A job on task `task_id`'s worktree returned.
    pub(crate) fn end(&mut self, task_id: &str) {
        if let Some(n) = self.0.get_mut(task_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.0.remove(task_id);
            }
        }
    }

    /// Whether a job on task `task_id`'s worktree has not returned.
    pub(crate) fn busy(&self, task_id: &str) -> bool {
        self.0.contains_key(task_id)
    }
}

struct LiveRun {
    run: Run,
    /// The workflow this run follows: the blueprint it started with, from
    /// its saved snapshot. Every state-machine and prompt call for the run
    /// uses it, never the app-wide blueprint.
    blueprint: Blueprint,
    /// The run's saved workflow could not be read, so `blueprint` is only a
    /// placeholder and no action may move the run on. Not persisted: it is
    /// derived again on every load.
    blueprint_broken: bool,
    task_slug: String,
    /// The task's worktree: every stage's agent runs here.
    cwd: PathBuf,
    /// The pane key of that worktree's member, fixed when the run started.
    member_key: String,
    probe: ResultProbe,
    /// When the stage's agent was first seen idle with no result.
    idle_since: Option<Instant>,
    /// When the current attempt's tab opened (or the run was reloaded at
    /// startup), until its agent reports any state; `None` once it has.
    launched_at: Option<Instant>,
    /// The current attempt's tab has had an agent record of its own. Its
    /// record going away after that means the agent exited.
    seen_record: bool,
    /// The run was reloaded at startup and the current attempt's agent has
    /// not been seen since: no record within [`RELOAD_GRACE`] means it is
    /// gone, not that it never started.
    reloaded: bool,
    /// This instance's lock on the run's `run.lock`, held for as long as
    /// the run is loaded. `None`: another instance drives the run, and this
    /// one shows it without ticking, saving or offering its buttons.
    lease: Option<std::fs::File>,
    /// The user's answer while its line is being typed into the current
    /// attempt's agent, until the agent is confirmed running and the line
    /// sent. Should the agent turn out gone, the answer goes to a fresh
    /// attempt instead of being lost.
    typing_answer: Option<String>,
    /// When this instance saw the run complete or fail; `None` while it is
    /// active, and for a run that had ended before it was loaded. Not
    /// persisted.
    ended_at: Option<Instant>,
    /// The commit a `watch_ci` stage pushed, and when. Not persisted: after
    /// a reload the watch pushes again (a no-op when the remote is current)
    /// and its clocks start over.
    ci_watch: Option<CiWatch>,
    /// The attempt count a CI watcher serves (see [`needs_ci_watcher`]):
    /// set when the watch starts, so it never gets a second watcher.
    watching: Option<usize>,
    /// The attempt count an item's branch is being prepared for, before its
    /// stage launches ([`HarnessWorkspace::prepare_then_launch`]); cleared
    /// when the preparation returns. Not persisted.
    preparing: Option<usize>,
    /// The quiet and waiting clocks of the current attempt's agent and
    /// screen, for telling why it stopped. Not persisted.
    watch: ScreenWatch,
    /// What this session has done towards continuing a limited run. Not
    /// persisted: after a restart it starts over.
    limit: LimitWait,
    /// A nudge, correction or resume whose send failed, to be sent once
    /// more on the next tick. Not persisted.
    resend: Option<Resend>,
    /// The skills the latest verify attempt was handed, set at its launch
    /// ([`prepare_verify_launch`]). Not persisted: after a restart it is
    /// `None`, and its source is worked out again when it is needed
    /// ([`rebuilt_source`]).
    skills: Option<::factory::PreparedSkills>,
}

/// What this session has done towards continuing a run that waits out a
/// usage limit; cleared when it continues, starts over or parks.
#[derive(Debug, Default)]
pub(crate) struct LimitWait {
    /// When this session first saw the limit due (its reset passed, or
    /// **Continue now**): the wait for a readable screen counts from here,
    /// not from the reset, which may have passed while the app was closed.
    due_since: Option<Instant>,
    /// The user asked to continue now (**Continue now**).
    now: bool,
    /// Keys are being sent to its agent, or its agent is being checked.
    busy: bool,
    /// A limit menu's option was typed, without Enter, and when: a menu
    /// still showing it on a later read takes an Enter.
    picked: Option<(u32, Instant)>,
    /// Sends to its agent that could not be confirmed.
    failed_sends: u32,
}

/// What a running CI watch pushed.
struct CiWatch {
    pushed: String,
    pushed_at: Instant,
}

impl LiveRun {
    fn held(&self) -> bool {
        self.lease.is_some()
    }
}

impl FactoryState {
    /// The workflows (and a warning per user file that did not load), and
    /// the resumable runs of `tasks` from disk, so a restart resumes polling
    /// and a failed run can still be retried.
    pub(crate) fn load(
        data_dir: &Path,
        tasks: &[worktrees::Task],
    ) -> (FactoryState, Vec<String>) {
        let sources = load_workflows(data_dir);
        let (workflows, warnings) = (loaded_workflows(&sources), workflow_warnings(&sources));
        let tasks_root = data_dir.join("tasks");
        let now = super::now_stamp();
        let mut runs = HashMap::new();
        let mut parked_on_load = Vec::new();
        for (slug, run) in resumable_runs(&tasks_root, tasks) {
            let Some(member) = tasks
                .iter()
                .find(|t| t.id == run.task_id)
                .and_then(|t| t.members.first())
            else {
                continue;
            };
            let runs_dir = ::factory::runs_dir(&tasks_root, &slug);
            // Another instance (the Dev and release builds share this data)
            // may be driving the run: then this one only shows it.
            let lease = lease_run(&runs_dir, &run.id).unwrap_or_else(|e| {
                log::warn!("could not take the lease on factory run {}: {e}", run.id);
                None
            });
            let current = workflow_named(&workflows, &run.blueprint).clone();
            let (live, parked) = adopt_run(
                &runs_dir,
                slug,
                run,
                member.path.clone(),
                &member.worktree_id,
                lease,
                &current,
                &now,
            );
            if parked {
                parked_on_load.push(live.run.id.clone());
            }
            runs.insert(live.run.id.clone(), live);
        }
        repair_loaded_chains(&mut runs, &tasks_root, &now);
        let state = FactoryState {
            workflows,
            runs,
            parked_on_load,
            draining: false,
            restacking: std::collections::HashSet::new(),
            marking_ready: std::collections::HashSet::new(),
            worktree_jobs: WorktreeJobs::default(),
            started_at: now.trim().parse().unwrap_or(0),
            awake: false,
            skill_asks: HashMap::new(),
            skills_approved: Default::default(),
            unheld_read_at: None,
            unheld_reading: false,
        };
        (state, warnings)
    }
}

/// [`repair_chain`] every split idea among `runs` this instance drives,
/// with its items, and [`repair_stopped_chain`] every stopped one, saving
/// each run that changed.
fn repair_loaded_chains(runs: &mut HashMap<String, LiveRun>, tasks_root: &Path, now: &str) {
    let ideas: Vec<String> = runs
        .values()
        .filter(|l| l.held() && l.run.parent.is_none())
        .filter(|l| matches!(l.run.state, RunState::Split { .. }) || l.run.is_stopped())
        .map(|l| l.run.id.clone())
        .collect();
    for idea_id in ideas {
        let mut idea = runs[&idea_id].run.clone();
        let bp = runs[&idea_id].blueprint.clone();
        let mut items: Vec<Run> = runs
            .values()
            .filter(|l| l.run.parent.as_deref() == Some(idea_id.as_str()))
            .map(|l| l.run.clone())
            .collect();
        let repaired = repair_chain(&mut idea, &mut items, now);
        let stopped = repair_stopped_chain(&idea, &mut items, &bp, now);
        if !repaired && !stopped {
            continue;
        }
        for run in std::iter::once(idea).chain(items) {
            let Some(live) = runs.get_mut(&run.id).filter(|l| l.held() && l.run != run) else {
                continue;
            };
            live.run = run;
            let dir = ::factory::runs_dir(tasks_root, &live.task_slug);
            if let Err(e) = ::factory::save_run(&dir, &live.run) {
                log::warn!("could not save factory run {}: {e}", live.run.id);
            }
        }
    }
}

/// The blueprint a reloaded `run` follows, and the note to show when its
/// snapshot was written late. A run's own snapshot wins over `current`. A
/// run with none (one started before snapshots) gets one written from
/// `current` now, and `snapshot_late` is set on it for the caller to save.
/// `Err` is the reason to fail the run: its snapshot is unreadable.
fn run_blueprint(
    runs_dir: &Path,
    run: &mut Run,
    current: &Blueprint,
) -> Result<(Blueprint, Option<String>), String> {
    const LATE: &str = "workflow saved when this run was reloaded";
    let bp = match ::factory::load_blueprint_snapshot(runs_dir, &run.id) {
        Ok(Some(bp)) => bp,
        Ok(None) => {
            ::factory::save_blueprint_snapshot(runs_dir, &run.id, current)
                .map_err(|e| format!("the run's saved workflow could not be written ({e})"))?;
            run.snapshot_late = true;
            current.clone()
        }
        Err(e) => return Err(format!("the run's saved workflow could not be read ({e})")),
    };
    Ok((bp, run.snapshot_late.then(|| LATE.to_string())))
}

/// [`::factory::lease_run`], serialized with the board load's lease probes.
fn lease_run(runs_dir: &Path, run_id: &str) -> std::io::Result<Option<std::fs::File>> {
    let _gate = super::factory_load::lease_gate();
    ::factory::lease_run(runs_dir, run_id)
}

/// What an action on a run with an unreadable saved workflow says.
fn broken_workflow_note(task: &str) -> String {
    format!(
        "‘{task}’: this run's saved workflow could not be read, so it cannot go on. Start a new run."
    )
}

/// A run read from disk, as a [`LiveRun`] of this instance. With a `lease`
/// the run is also repaired and saved as needed: its snapshot is loaded (or
/// written late, or an active run failed for a broken one; a finished one
/// is only marked), and a stage that never got its tab waits for the user's
/// Retry. Without one another instance drives the run, and this one only
/// shows it. The flag says the run was parked here, for the caller to tell
/// the user once it can.
#[allow(clippy::too_many_arguments)]
fn adopt_run(
    runs_dir: &Path,
    task_slug: String,
    mut run: Run,
    cwd: PathBuf,
    worktree_id: &str,
    lease: Option<std::fs::File>,
    current: &Blueprint,
    now: &str,
) -> (LiveRun, bool) {
    let before = run.clone();
    let mut blueprint_broken = false;
    let blueprint = if lease.is_some() {
        match run_blueprint(runs_dir, &mut run, current) {
            Ok((bp, _)) => bp,
            Err(reason) => {
                log::warn!("factory run {}: {reason}", run.id);
                if run.is_active() {
                    let stage = run_stage(&run);
                    run.state = RunState::Failed { stage, reason };
                }
                blueprint_broken = true;
                current.clone()
            }
        }
    } else {
        match ::factory::load_blueprint_snapshot(runs_dir, &run.id) {
            Ok(Some(bp)) => bp,
            Ok(None) => current.clone(),
            Err(_) => {
                blueprint_broken = true;
                current.clone()
            }
        }
    };
    // A stage that never got its tab (the app quit in between), or a
    // foreman stage cut short: nothing would ever finish it, so it
    // waits for the user's Retry. A CI watch is resumed by the tick instead.
    let interrupted = lease.is_some() && interrupted_on_load(&run, &blueprint);
    if interrupted {
        run.stalled(StallCause::Interrupted, now);
    }
    if lease.is_some()
        && run != before
        && let Err(e) = ::factory::save_run(runs_dir, &run)
    {
        log::warn!("could not save factory run {}: {e}", run.id);
    }
    let member_key = a2a_broker::task_member_pane_key(&run.task_id, worktree_id);
    // A stage still running: its agent has [`RELOAD_GRACE`] to show
    // up again, or the run parks as exited (after a reboot, say).
    let reloaded = lease.is_some() && matches!(run.state, RunState::Running { .. });
    // Its tab may still show lines from before the restart (a park and a
    // resume, a limit and a continue): the first screen read is stale.
    let watch = if lease.is_some() {
        ScreenWatch::loaded()
    } else {
        ScreenWatch::default()
    };
    let live = LiveRun {
        run,
        blueprint,
        blueprint_broken,
        task_slug,
        cwd,
        member_key,
        probe: ResultProbe::new(),
        idle_since: None,
        launched_at: reloaded.then(Instant::now),
        seen_record: false,
        reloaded,
        lease,
        typing_answer: None,
        ended_at: None,
        ci_watch: None,
        watching: None,
        preparing: None,
        watch,
        limit: LimitWait::default(),
        resend: None,
        skills: None,
    };
    (live, interrupted)
}

/// A new item run of the idea `parent`, leased here by `lease` (`None`: it
/// is another instance's, read from disk): it shares the idea's task,
/// worktree and workflow.
fn item_live(parent: &LiveRun, run: Run, lease: Option<std::fs::File>) -> LiveRun {
    LiveRun {
        run,
        blueprint: parent.blueprint.clone(),
        blueprint_broken: false,
        task_slug: parent.task_slug.clone(),
        cwd: parent.cwd.clone(),
        member_key: parent.member_key.clone(),
        probe: ResultProbe::new(),
        idle_since: None,
        launched_at: None,
        seen_record: false,
        reloaded: false,
        lease,
        typing_answer: None,
        ended_at: None,
        ci_watch: None,
        watching: None,
        preparing: None,
        watch: ScreenWatch::default(),
        limit: LimitWait::default(),
        resend: None,
        skills: None,
    }
}

/// How often the runs this instance shows but another instance drives are
/// read again from disk, as often as an open board is.
const UNHELD_REFRESH: Duration = Duration::from_secs(5);

/// Whether a read of the unheld runs may start: none is in flight
/// (`reading`), and the last one started at least [`UNHELD_REFRESH`] ago.
fn unheld_refresh_due(reading: bool, last: Option<Instant>, now: Instant) -> bool {
    !reading && last.is_none_or(|at| now.saturating_duration_since(at) >= UNHELD_REFRESH)
}

/// What a background read of the runs another instance drives needs: each
/// runs folder holding one, with those runs.
#[derive(Debug, Default)]
struct UnheldRequest {
    dirs: BTreeMap<PathBuf, Vec<UnheldAsk>>,
    /// Stage agents run in tmux on this Mac. Without it they ran in the
    /// app that opened them, and are gone with it.
    has_tmux: bool,
}

/// One run [`UnheldRequest`] asks about: its id, its worktree and the pane
/// key of its stage tabs, to look for its stage's result and tmux session.
#[derive(Debug)]
struct UnheldAsk {
    id: String,
    cwd: PathBuf,
    member_key: String,
}

/// What the read saw of a free run's current stage, `Running` in tab
/// `tab_id` on attempt number `attempts`: whether its result file has
/// content, and, when it has none, whether the tab's tmux session is there
/// (`None`: not asked, or tmux did not answer).
#[derive(Debug, Clone, PartialEq, Eq)]
struct StageSeen {
    tab_id: u64,
    attempts: usize,
    result_written: bool,
    session: Option<bool>,
}

/// The tab of `run`'s current stage while it is `Running` in one; `None`
/// for any other state, and for a foreman stage or CI watch, which has none.
fn running_tab(run: &Run) -> Option<u64> {
    matches!(run.state, RunState::Running { .. })
        .then(|| run.current()?.tab_id)
        .flatten()
}

/// What [`StageSeen`] says of `run` (read from disk) in worktree `cwd`,
/// whose tabs are in pane set `member_key`; `None` when no tab is running
/// a stage. Asks tmux (when `has_tmux`), so runs off the UI thread.
fn see_stage(run: &Run, cwd: &Path, member_key: &str, has_tmux: bool) -> Option<StageSeen> {
    let tab_id = running_tab(run)?;
    let cur = run.current()?;
    let dir = ::factory::stage_dir(cwd, &run.id, &cur.stage, cur.attempt);
    let result_written = has_content(&dir.join("result.json"));
    let session = match (result_written, has_tmux) {
        (true, _) => None,
        // An agent run without tmux ended with the app that ran it.
        (false, false) => Some(false),
        (false, true) => {
            crate::tmux::session_exists(&crate::tmux::session_name(member_key, tab_id))
        }
    };
    Some(StageSeen {
        tab_id,
        attempts: run.attempts.len(),
        result_written,
        session,
    })
}

/// Whether a free run may be taken over, as far as its current stage's
/// agent goes: not while that agent may still be working in a tab this
/// instance does not have, since the tick would park the run as tab closed
/// and a Retry start a second agent beside it. A stage running in a tab is
/// taken over once its result is written, its tab is open here
/// (`tab_open`) or its tmux session is known to be gone, as `seen` (from
/// this run as it is now) says. Any other run is taken over at once.
fn may_take_over(run: &Run, seen: Option<&StageSeen>, tab_open: bool) -> bool {
    let Some(tab_id) = running_tab(run) else {
        return true;
    };
    seen.filter(|s| s.tab_id == tab_id && s.attempts == run.attempts.len())
        .is_some_and(|s| s.result_written || tab_open || s.session == Some(false))
}

/// Whether no other holder has the lease on run `run_id` of `runs_dir`,
/// so this instance may write its file: only when the probe found it free.
/// A lock that can't be probed (a link, a pipe or a hard link there) counts
/// as held.
fn lease_free(runs_dir: &Path, run_id: &str) -> bool {
    match ::factory::run_locked_elsewhere(runs_dir, run_id) {
        Ok(locked) => !locked,
        Err(e) => {
            log::warn!("could not probe the lease on factory run {run_id}: {e}");
            false
        }
    }
}

/// The [`UnheldRequest`] for `runs`: every one this instance does not hold,
/// by its runs folder under `tasks_root`. `None` when it holds them all, so
/// no read starts.
fn unheld_request(
    runs: &HashMap<String, LiveRun>,
    tasks_root: &Path,
    has_tmux: bool,
) -> Option<UnheldRequest> {
    let mut req = UnheldRequest {
        has_tmux,
        ..Default::default()
    };
    for live in runs.values().filter(|l| !l.held()) {
        req.dirs
            .entry(::factory::runs_dir(tasks_root, &live.task_slug))
            .or_default()
            .push(UnheldAsk {
                id: live.run.id.clone(),
                cwd: live.cwd.clone(),
                member_key: live.member_key.clone(),
            });
    }
    (!req.dirs.is_empty()).then_some(req)
}

/// The runs another instance drives, as read from disk.
#[derive(Debug, Default)]
struct UnheldRead {
    /// Every run of each runs folder asked about.
    dirs: BTreeMap<PathBuf, Vec<Run>>,
    /// The runs asked about whose `run.json` is gone.
    gone: std::collections::HashSet<String>,
    /// The runs asked about whose lease no one holds: their holder quit.
    free: std::collections::HashSet<String>,
    /// What was seen of each free run's stage running in a tab.
    seen: HashMap<String, StageSeen>,
}

/// Read the runs of `req` from disk, and probe their leases. Runs on a
/// background thread.
fn read_unheld(req: UnheldRequest) -> UnheldRead {
    let mut read = UnheldRead::default();
    let has_tmux = req.has_tmux;
    for (dir, asks) in req.dirs {
        let on_disk = ::factory::load_runs(&dir);
        for ask in asks {
            let id = ask.id;
            // Only a missing file drops a run: `load_runs` also leaves out a
            // run it could not read this time. Looked at without following a
            // link; one that can't be looked at keeps the run as it is.
            match ::factory::run_saved(&dir, &id) {
                Ok(true) => {}
                Ok(false) => {
                    read.gone.insert(id);
                    continue;
                }
                Err(e) => {
                    log::warn!("could not read factory run {id}: {e}");
                    continue;
                }
            }
            let free = {
                let _gate = super::factory_load::lease_gate();
                ::factory::run_locked_elsewhere(&dir, &id)
            };
            match free {
                Ok(false) => {
                    if let Some(seen) = on_disk
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| see_stage(r, &ask.cwd, &ask.member_key, has_tmux))
                    {
                        read.seen.insert(id.clone(), seen);
                    }
                    read.free.insert(id);
                }
                Ok(true) => {}
                Err(e) => log::warn!("could not probe the lease on factory run {id}: {e}"),
            }
        }
        read.dirs.insert(dir, on_disk);
    }
    read
}

/// What landing an [`UnheldRead`] changed.
#[derive(Debug, Default, PartialEq, Eq)]
struct UnheldApplied {
    /// A run was replaced, added or dropped: the UI repaints.
    changed: bool,
    /// The worktrees of the runs that changed, whose agent status is
    /// counted again (a finished run's tabs no longer count).
    cwds: Vec<PathBuf>,
    /// Loaded runs this instance still does not hold whose lease is free,
    /// to take over once [`takeover_ready`] says so.
    free: Vec<String>,
    /// What the read saw of their stages ([`UnheldRead::seen`]).
    seen: HashMap<String, StageSeen>,
}

/// Land `read` on `runs`, never saving one: each run this instance does not
/// hold becomes its copy on disk, a run whose `run.json` is gone is
/// dropped, and the runs the holder added to a loaded chain (an idea's new
/// items) are added, not held. A run this instance took the lease of while
/// the read was out is left alone.
fn apply_unheld_read(
    runs: &mut HashMap<String, LiveRun>,
    tasks_root: &Path,
    read: UnheldRead,
) -> UnheldApplied {
    let mut out = UnheldApplied::default();
    let touched = |out: &mut UnheldApplied, cwd: &Path| {
        out.changed = true;
        if !out.cwds.iter().any(|c| c == cwd) {
            out.cwds.push(cwd.to_path_buf());
        }
    };
    for (dir, on_disk) in &read.dirs {
        let in_dir = |l: &LiveRun| !l.held() && ::factory::runs_dir(tasks_root, &l.task_slug) == *dir;
        let ids: Vec<String> = runs.values().filter(|l| in_dir(l)).map(|l| l.run.id.clone()).collect();
        for id in ids {
            if read.gone.contains(&id) {
                if let Some(live) = runs.remove(&id) {
                    touched(&mut out, &live.cwd);
                }
                continue;
            }
            let Some(disk) = on_disk.iter().find(|r| r.id == id) else {
                continue;
            };
            let live = runs.get_mut(&id).expect("listed above");
            if live.run == *disk {
                continue;
            }
            live.run = disk.clone();
            // As the holder's save does: the tabs of a run that just ended
            // stay muted a while.
            live.ended_at = match (live.run.is_active(), live.ended_at) {
                (true, _) => None,
                (false, at) => at.or_else(|| Some(Instant::now())),
            };
            let cwd = live.cwd.clone();
            touched(&mut out, &cwd);
        }
        // The holder split an idea or started its next item: the new runs
        // of a chain shown here, with the same filters a load uses.
        let added: Vec<Run> = on_disk
            .iter()
            .filter(|r| !runs.contains_key(&r.id) && chain_member_kept(r, on_disk))
            .filter(|r| {
                runs.values()
                    .any(|l| in_dir(l) && chain_root(&l.run) == chain_root(r))
            })
            .cloned()
            .collect();
        for run in added {
            let root = chain_root(&run).to_string();
            let Some(parent) = runs
                .values()
                .filter(|l| in_dir(l) && chain_root(&l.run) == root)
                .min_by_key(|l| l.run.parent.is_some())
            else {
                continue;
            };
            let live = item_live(parent, run, None);
            let cwd = live.cwd.clone();
            runs.insert(live.run.id.clone(), live);
            touched(&mut out, &cwd);
        }
    }
    out.free = read
        .free
        .into_iter()
        .filter(|id| runs.get(id).is_some_and(|l| !l.held()))
        .collect();
    out.free.sort();
    out.seen = read.seen;
    out
}

/// Which of the free runs `applied` found to take over: one per chain (the
/// takeover adopts the whole chain), and none of a chain a run of which
/// [`may_take_over`] refuses (a stage whose agent may still be working in a
/// tab this instance does not have). `tab_open` says whether pane set
/// `key` here has tab `tab_id`.
fn takeover_ready(
    runs: &HashMap<String, LiveRun>,
    applied: &UnheldApplied,
    tab_open: impl Fn(&str, u64) -> bool,
) -> Vec<String> {
    let free: Vec<&LiveRun> = applied.free.iter().filter_map(|id| runs.get(id)).collect();
    // Every run of each chain this instance shows but does not hold: one
    // held elsewhere still, or found since the read, blocks it as well.
    let blocked: std::collections::HashSet<&str> = runs
        .values()
        .filter(|l| !l.held())
        .filter(|l| {
            let open = running_tab(&l.run).is_some_and(|tab| tab_open(&l.member_key, tab));
            !may_take_over(&l.run, applied.seen.get(&l.run.id), open)
        })
        .map(|l| chain_root(&l.run))
        .collect();
    let mut roots = std::collections::HashSet::new();
    free.into_iter()
        .filter(|l| !blocked.contains(chain_root(&l.run)))
        .filter(|l| roots.insert(chain_root(&l.run).to_string()))
        .map(|l| l.run.id.clone())
        .collect()
}

/// Whether a run of `task` may be taken over: the task is known, not
/// archived, and has one repo, as for the runs a restart loads
/// ([`resumable_runs`]).
fn takes_over(task: Option<&worktrees::Task>) -> bool {
    task.is_some_and(|t| !t.archived && t.members.len() == 1)
}

/// Adopt the runs of one chain read from `runs_dir` into `runs`, as a load
/// does: `first` with the lease the caller took, each of `rest` with its
/// own lease if it is free. The runs parked as interrupted, for the caller
/// to tell the user about if it should.
#[allow(clippy::too_many_arguments)]
fn adopt_chain(
    runs: &mut HashMap<String, LiveRun>,
    workflows: &[Blueprint],
    runs_dir: &Path,
    task_slug: &str,
    cwd: &Path,
    worktree_id: &str,
    first: (Run, std::fs::File),
    rest: Vec<Run>,
    now: &str,
) -> Vec<String> {
    let leased = rest.into_iter().map(|r| {
        let lease = lease_run(runs_dir, &r.id).unwrap_or_else(|e| {
            log::warn!("could not take the lease on factory run {}: {e}", r.id);
            None
        });
        (r, lease)
    });
    let mut parked = Vec::new();
    for (run, lease) in std::iter::once((first.0, Some(first.1))).chain(leased) {
        let current = workflow_named(workflows, &run.blueprint).clone();
        let (live, was_parked) = adopt_run(
            runs_dir,
            task_slug.to_string(),
            run,
            cwd.to_path_buf(),
            worktree_id,
            lease,
            &current,
            now,
        );
        if was_parked {
            parked.push(live.run.id.clone());
        }
        runs.insert(live.run.id.clone(), live);
    }
    parked
}

/// Take over `run_id`, loaded here but driven by another instance that has
/// let go of its lease (it quit), with the rest of its chain: each is read
/// from disk again and adopted with its lease, exactly as a load at startup
/// would, so a stage still running gets [`RELOAD_GRACE`] and a written
/// result is read on the next tick. Runs of the chain this instance holds
/// already are kept as they are. `None` when its lease could not be taken
/// (another instance was first) or the run is no longer on disk; the
/// loaded copy is then left alone. `Some`: the runs parked as interrupted.
#[allow(clippy::too_many_arguments)]
fn take_over_chain(
    runs: &mut HashMap<String, LiveRun>,
    workflows: &[Blueprint],
    runs_dir: &Path,
    task_slug: &str,
    cwd: &Path,
    worktree_id: &str,
    run_id: &str,
    now: &str,
) -> Option<Vec<String>> {
    let lease = match lease_run(runs_dir, run_id) {
        Ok(Some(lease)) => lease,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("could not take the lease on factory run {run_id}: {e}");
            return None;
        }
    };
    // Read again now that this instance holds it: the holder may have
    // saved after the background read.
    let on_disk = ::factory::load_runs(runs_dir);
    let run = on_disk
        .iter()
        .find(|r| r.id == run_id)
        .filter(|r| chain_member_kept(r, &on_disk))
        .cloned()?;
    let root = chain_root(&run).to_string();
    let rest: Vec<Run> = on_disk
        .iter()
        .filter(|r| r.id != run_id && chain_root(r) == root)
        .filter(|r| !runs.get(&r.id).is_some_and(LiveRun::held))
        .filter(|r| chain_member_kept(r, &on_disk))
        .cloned()
        .collect();
    for id in std::iter::once(run_id).chain(rest.iter().map(|r| r.id.as_str())) {
        runs.remove(id);
    }
    Some(adopt_chain(
        runs,
        workflows,
        runs_dir,
        task_slug,
        cwd,
        worktree_id,
        (run, lease),
        rest,
        now,
    ))
}

/// `<data_dir>/factory/repos`: where openOrchestra keeps each repo's
/// verification skill (`<repo key>/verify/SKILL.md`).
pub(crate) fn skill_store(data_dir: &Path) -> PathBuf {
    data_dir.join("factory").join("repos")
}

/// Before the verify stage's attempt of `live` renders its prompt: hand it
/// the repo's skills ([`::factory::prepare_skills`], keyed by `repo_root`,
/// the main worktree of the run's repo, in `store`) and a free port, as its
/// `skills` input, and keep what was handed on `live`. Any other stage:
/// nothing. `Ok(Some(review))`, and nothing handed, when the skill the
/// agent would follow is not one the owner approved as it is now
/// ([`::factory::skill_to_review`]): the stage is to wait for that. The
/// error is the reason the stage fails with.
fn prepare_verify_launch(
    live: &mut LiveRun,
    stage: &str,
    store: &Path,
    repo_root: Option<&Path>,
) -> Result<Option<::factory::SkillReview>, String> {
    if live.blueprint.verify_stage() != Some(stage)
        || live.run.current().is_none_or(|cur| cur.stage != stage)
    {
        return Ok(None);
    }
    let fail = |e: &dyn std::fmt::Display| format!("could not prepare the verify skills ({e})");
    let root = repo_root.ok_or_else(|| fail(&"the task's repository is not known"))?;
    let key = ::factory::repo_key(root);
    if let Some(review) = ::factory::skill_to_review(&live.cwd, store, &key).map_err(|e| fail(&e))? {
        return Ok(Some(review));
    }
    let prepared = ::factory::prepare_skills(&live.cwd, store, &key).map_err(|e| fail(&e))?;
    let port = free_port().map_err(|e| fail(&e))?;
    if let Some(cur) = live.run.current_mut() {
        cur.inputs
            .insert("skills".into(), verify_skills_input(&prepared, port));
    }
    live.skills = Some(prepared);
    Ok(None)
}

/// The verify stage's `skills` input: the two skill paths, what the
/// verification skill is, and the port to start the app on. A kept skill no
/// run has proven is a draft too, so a working run can complete it before
/// it is saved.
fn verify_skills_input(prepared: &::factory::PreparedSkills, port: u16) -> String {
    let what = match prepared.source {
        ::factory::SkillSource::Repo(_) => "the repo's own; don't change it",
        _ if prepared.draft => "a draft: complete it as you learn the app",
        _ => "kept by openOrchestra",
    };
    format!(
        "verification skill: {} ({what})\nmerge-risk skill: {}\nport: {port}",
        prepared.verify.display(),
        prepared.merge_risk.display()
    )
}

/// Whether the result just applied to attempt `index` of `run` finished
/// `bp`'s verify stage Done (a result sent back for a correction did
/// not): the step it took then waits for [`after_verify`].
fn verify_finished(run: &Run, bp: &Blueprint, index: usize) -> bool {
    run.attempts.get(index).is_some_and(|a| {
        bp.verify_stage() == Some(a.stage.as_str())
            && matches!(a.result, Some(::factory::StageResult::Done { .. }))
    })
}

/// Where a finished verify attempt's skill is kept ([`::factory::save_after_verify`]):
/// the store, the repo's key, and the source its launch handed it, when
/// this session launched it.
#[derive(Debug, Clone)]
struct SkillSave {
    store: PathBuf,
    key: String,
    source: Option<::factory::SkillSource>,
}

/// What [`after_verify`] found once a verify attempt finished Done.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AfterVerify {
    /// The branch's change verified ([`change_id`]); `None` when it could
    /// not be read, which the handoff counts as changed.
    change: Option<String>,
    skill: ::factory::SkillChange,
    /// The note the stage fails with when the attempt left the worktree
    /// changed outside `.harness/` ([`verify_left_changes`]).
    left: Option<String>,
}

/// The note a verify attempt that left the worktree changed fails with,
/// from `git status --porcelain -z` (`status`): each path changed or
/// untracked outside `.harness/` (the factory's own files), the first
/// three named. `None` when there is none. Nothing is restored: the files
/// may be the owner's or the agent's, so they are only named (R24).
pub(crate) fn verify_left_changes(status: &str) -> Option<String> {
    let mut paths = Vec::new();
    let mut fields = status.split('\0').filter(|f| !f.is_empty());
    while let Some(entry) = fields.next() {
        let (Some(xy), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        // A rename or copy names its other path in the next field.
        if xy.contains(['R', 'C']) {
            fields.next();
        }
        let ours = path == ".harness" || path.starts_with(".harness/");
        if !ours && !path.is_empty() {
            paths.push(path.to_string());
        }
    }
    let (first, rest) = paths.split_at(paths.len().min(3));
    let mut named = first.join(", ");
    match rest.len() {
        0 if first.is_empty() => return None,
        0 => {}
        n => named.push_str(&format!(" and {n} more")),
    }
    Some(format!(
        "verify left changes in the worktree ({named}); clean them up and Retry"
    ))
}

/// `git status --porcelain -z` in `cwd`, read with `runner`.
fn worktree_status(runner: &impl worktrees::CommandRunner, cwd: &Path) -> Result<String, String> {
    let out = runner
        .run(Some(cwd), "git", &["status", "--porcelain", "-z"])
        .map_err(|e| e.to_string())?;
    if out.status != Some(0) {
        return Err(format!("git status failed: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// The source of the verification skill a verify attempt in `cwd` was
/// handed, worked out again when this session did not launch it (after a
/// restart): the repo's own, else the kept one, else the draft.
fn rebuilt_source(cwd: &Path, store: &Path, key: &str) -> ::factory::SkillSource {
    if let Some(path) = ::factory::repo_skill(cwd) {
        ::factory::SkillSource::Repo(path)
    } else if ::factory::kept_skill(store, key).is_some() {
        ::factory::SkillSource::Kept
    } else {
        ::factory::SkillSource::Draft
    }
}

/// Off the UI thread, once a verify attempt in `cwd` finished Done: read
/// the branch's change on `base` ([`branch_change`]) with `runner`, keep
/// what the attempt learned about the skill (`save`, with whether the app
/// `works` and its `gotchas`), and check it left the worktree as it found
/// it ([`verify_left_changes`]). Neither of the first two failing stops
/// the run: an unread change counts as changed at the handoff, and a skill
/// not saved is only logged; an unread status is only logged too (the next
/// item's cut checks the tree again).
fn after_verify<R: worktrees::CommandRunner + Clone>(
    runner: &R,
    cwd: &Path,
    base: Option<&str>,
    save: Option<&SkillSave>,
    works: bool,
    gotchas: &[String],
) -> AfterVerify {
    let change = branch_change(runner, cwd, base)
        .inspect_err(|e| log::warn!("factory: could not read the verified change: {e}"))
        .ok();
    let skill = save
        .and_then(|save| {
            let source = save
                .source
                .clone()
                .unwrap_or_else(|| rebuilt_source(cwd, &save.store, &save.key));
            ::factory::save_after_verify(cwd, &save.store, &save.key, &source, works, gotchas)
                .inspect_err(|e| log::warn!("factory: could not keep the verification skill: {e}"))
                .ok()
        })
        .unwrap_or_default();
    let left = worktree_status(runner, cwd)
        .inspect_err(|e| log::warn!("factory: could not read the worktree's status after verify: {e}"))
        .ok()
        .and_then(|status| verify_left_changes(&status));
    AfterVerify { change, skill, left }
}

/// Record on verify attempt `index` of `run` what [`after_verify`] found:
/// the change it verified, and under its outputs' `gotchas_added` the
/// gotchas added to the kept skill (the app's key: it replaces any the
/// agent wrote there), so its record shows them after a restart.
fn record_after_verify(run: &mut Run, index: usize, done: &AfterVerify) {
    let Some(attempt) = run.attempts.get_mut(index) else {
        return;
    };
    let Some(::factory::StageResult::Done { outputs, .. }) = &mut attempt.result else {
        return;
    };
    outputs.insert(
        "gotchas_added".to_string(),
        serde_json::json!(done.skill.gotchas_added),
    );
    attempt.verified_change = done.change.clone();
}

/// Whether the step `run` took when its verify attempt finished may go
/// ahead once [`after_verify`] returns: it has the `attempts` and `state`
/// it had then (no Stop, Retry or other move meanwhile).
fn verify_step_due(run: &Run, attempts: usize, state: &RunState) -> bool {
    run.attempts.len() == attempts && run.state == *state
}

/// A port nothing listens on now: bound on 127.0.0.1 and let go. Another
/// program could take it before the app starts; that small race is
/// accepted.
fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

/// The workflow every run falls back to, and New Task starts on.
pub(crate) const DEFAULT_WORKFLOW: &str = "Request to PR";

/// Where a listed workflow comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Shipped with the app; never written.
    Builtin,
    /// `<data_dir>/factory/workflows/<folder>`: the folder.
    Folder(PathBuf),
    /// The old single `<data_dir>/factory/blueprint.yaml`: its folder,
    /// `factory/`.
    Legacy(PathBuf),
}

impl Origin {
    /// The workflow's file, for a user source.
    fn file(&self) -> Option<PathBuf> {
        match self {
            Origin::Builtin => None,
            Origin::Folder(dir) | Origin::Legacy(dir) => Some(dir.join("blueprint.yaml")),
        }
    }
}

/// One entry of the workflow list: where it comes from, and the workflow
/// or why it did not load.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowSource {
    pub origin: Origin,
    pub workflow: Result<Blueprint, String>,
    /// A user workflow named like a built-in, whose entry it hides.
    pub replaces_builtin: bool,
    /// The workflow's name; for one that did not load, its folder name
    /// (`blueprint.yaml` for the legacy file).
    pub label: String,
}

/// Every workflow source: the built-ins, then each
/// `<data_dir>/factory/workflows/*/blueprint.yaml` (by path; folders whose
/// names start with `.` are skipped; one an interrupted save left aside is
/// put back first, and one a finished save left goes to `deleted/`) and
/// `<data_dir>/factory/blueprint.yaml`, loaded or not. A built-in that a
/// user workflow of its name replaces is left out. User workflows of the
/// same name are all listed; [`loaded_workflows`] keeps the later one.
pub(crate) fn load_workflows(data_dir: &Path) -> Vec<WorkflowSource> {
    let factory_dir = data_dir.join("factory");
    let workflows_dir = factory_dir.join("workflows");
    // Put back what an interrupted save set aside.
    for (dir, recovered) in [
        (
            &workflows_dir,
            super::workflow_store::recover_all(&workflows_dir, &super::now_stamp()),
        ),
        (&factory_dir, super::workflow_store::recover(&factory_dir)),
    ] {
        if let Err(e) = recovered {
            log::warn!(
                "could not recover an interrupted workflow save in {}: {e}",
                dir.display()
            );
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&workflows_dir)
        .into_iter()
        .flatten()
        .flatten()
        // `.<folder>.oo-saving` and `.<folder>.oo-old` are a save's, not workflows.
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path().join("blueprint.yaml"))
        // Not followed: a link or special file there is listed, as unreadable.
        .filter(|path| path.symlink_metadata().is_ok())
        .collect();
    files.sort();
    let mut user: Vec<WorkflowSource> = files
        .into_iter()
        .map(|file| {
            let dir = file.parent().expect("a file in a folder").to_path_buf();
            (Origin::Folder(dir), file)
        })
        .chain(
            Some((
                Origin::Legacy(factory_dir.clone()),
                factory_dir.join("blueprint.yaml"),
            ))
            .filter(|(_, file)| file.symlink_metadata().is_ok()),
        )
        .map(|(origin, file)| {
            let workflow = Blueprint::load(&file).map_err(|e| e.to_string());
            let label = match (&workflow, &origin) {
                (Ok(bp), _) => bp.name.clone(),
                (Err(_), Origin::Folder(dir)) => dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                (Err(_), _) => "blueprint.yaml".to_string(),
            };
            WorkflowSource {
                origin,
                workflow,
                replaces_builtin: false,
                label,
            }
        })
        .collect();
    let builtins = Blueprint::builtins();
    for source in &mut user {
        if let Ok(bp) = &source.workflow {
            source.replaces_builtin = builtins.iter().any(|b| b.name == bp.name);
        }
    }
    let replaced = |name: &str| {
        user.iter()
            .any(|s| s.replaces_builtin && s.workflow.as_ref().is_ok_and(|bp| bp.name == name))
    };
    let mut sources: Vec<WorkflowSource> = builtins
        .iter()
        .filter(|b| !replaced(&b.name))
        .map(|b| WorkflowSource {
            origin: Origin::Builtin,
            workflow: Ok(b.clone()),
            replaces_builtin: false,
            label: b.name.clone(),
        })
        .collect();
    sources.append(&mut user);
    sources
}

/// The workflows New Task offers: the built-ins, then each user workflow
/// of `sources` that loaded. One named like a workflow already listed takes
/// its place.
pub(crate) fn loaded_workflows(sources: &[WorkflowSource]) -> Vec<Blueprint> {
    let mut workflows = Blueprint::builtins();
    for source in sources.iter().filter(|s| s.origin != Origin::Builtin) {
        let Ok(bp) = &source.workflow else { continue };
        match workflows.iter_mut().find(|w| w.name == bp.name) {
            Some(slot) => *slot = bp.clone(),
            None => workflows.push(bp.clone()),
        }
    }
    workflows
}

/// A warning per user workflow of `sources` that did not load, and per one
/// that replaces an earlier user workflow of its name.
pub(crate) fn workflow_warnings(sources: &[WorkflowSource]) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut user_names: Vec<&str> = Vec::new();
    for source in sources {
        let Some(path) = source.origin.file() else {
            continue;
        };
        match &source.workflow {
            Err(e) => warnings.push(format!(
                "Factory workflow {} did not load ({e}); it is left out.",
                path.display()
            )),
            Ok(bp) if user_names.contains(&bp.name.as_str()) => warnings.push(format!(
                "Factory workflow {} has the same name as another one; it replaces it.",
                path.display()
            )),
            Ok(bp) => user_names.push(&bp.name),
        }
    }
    warnings
}

/// The workflow named `name` in `workflows`, else Request to PR (a run from
/// before snapshots, whose workflow is gone or was named `default`).
pub(crate) fn workflow_named<'a>(workflows: &'a [Blueprint], name: &str) -> &'a Blueprint {
    workflows
        .iter()
        .find(|w| w.name == name)
        .or_else(|| workflows.iter().find(|w| w.name == DEFAULT_WORKFLOW))
        .unwrap_or(&workflows[0])
}

/// What a start of a workflow that is no longer listed says.
fn unlisted_workflow_note(workflow: &str) -> String {
    format!("The factory workflow ‘{workflow}’ is not listed any more.")
}

/// What a start on a task whose agent (`agent`, as shown) the factory
/// cannot run says.
fn unsupported_task_agent_note(agent: &str) -> String {
    format!("The factory cannot run {agent} yet. Pick another agent for this task.")
}

/// Whether `kind`'s launch program is found on PATH.
pub(crate) fn agent_on_path(kind: &AgentKind) -> bool {
    agent_runtime::resolve_on_path(agent_runtime::default_invocation(kind).0).is_some()
}

/// Why New Task cannot start a factory run of the listed workflow named
/// `workflow` on a task of `task_kind`: it is not listed, or
/// [`workflow_refusal`] says why. Checked before the task is created.
pub(crate) fn factory_start_refusal(
    workflows: &[Blueprint],
    workflow: &str,
    task_kind: &AgentKind,
    review_agent: Option<&str>,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
) -> Option<String> {
    match workflows.iter().find(|w| w.name == workflow) {
        None => Some(unlisted_workflow_note(workflow)),
        Some(bp) => {
            let bp = with_review_agent(bp, task_kind, review_agent);
            workflow_refusal(&bp, task_kind, installed, overridden)
        }
    }
}

/// [`factory_start_refusal`] for New Task's **Next**: a refusal that
/// "Same as the task" (picked on the next step) would clear does not stop
/// it; Create still checks the choice made.
pub(crate) fn factory_next_refusal(
    workflows: &[Blueprint],
    workflow: &str,
    task_kind: &AgentKind,
    review_agent: Option<&str>,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
) -> Option<String> {
    let refusal = factory_start_refusal(workflows, workflow, task_kind, review_agent, installed, overridden)?;
    factory_start_refusal(workflows, workflow, task_kind, Some("same"), installed, overridden).map(|_| refusal)
}

/// New Task's choices for a run's review agent: the other agent (the
/// workflow's own `other`), the task's own, then each of `installed` the
/// factory can drive, as `(choice, label)`.
pub(crate) fn review_agent_options(installed: &[AgentKind]) -> Vec<(Option<String>, String)> {
    let mut options = vec![
        (None, "Other agent".to_string()),
        (Some("same".to_string()), "Same as the task".to_string()),
    ];
    options.extend(
        installed
            .iter()
            .filter(|kind| factory_supported(kind))
            .map(|kind| (Some(kind.as_str().to_string()), agent_display(kind))),
    );
    options
}

/// The workflow New Task's picker starts on: the one last started while it
/// is still listed, else Request to PR.
pub(crate) fn initial_workflow(last: Option<&str>, names: &[&str]) -> String {
    last.filter(|name| names.contains(name))
        .unwrap_or(DEFAULT_WORKFLOW)
        .to_string()
}

/// The agent that runs `stage` on a task of `task_kind`: the stage's own,
/// with `other` the second agent (Codex, or Claude Code on a Codex task),
/// else the task's.
pub(crate) fn stage_agent(stage: &::factory::Stage, task_kind: &AgentKind) -> AgentKind {
    match stage.agent.as_deref() {
        None => task_kind.clone(),
        Some("other") if *task_kind == AgentKind::Codex => AgentKind::ClaudeCode,
        Some("other") => AgentKind::Codex,
        Some(name) => AgentKind::from(name),
    }
}

/// The agent stage `stage` of `run` (following `bp`, on a task of
/// `task_kind`) launches on, with its flags: the stage's own agent, model
/// and effort; or, for an attempt moved to another agent at a usage limit,
/// that agent on its own model and effort (the stage's are named for its
/// own agent). `Err` with the note the stage fails with when that agent is
/// not one the factory runs ([`factory_supported`]).
fn stage_launch_agent(
    bp: &Blueprint,
    run: &Run,
    stage: &str,
    task_kind: &AgentKind,
) -> Result<(AgentKind, Vec<String>), String> {
    let switched = run
        .current()
        .filter(|a| a.stage == stage)
        .and_then(|a| a.switch.as_ref())
        .map(|s| AgentKind::from(s.to.as_str()));
    let (kind, flags) = match (bp.stage(stage), switched) {
        (_, Some(kind)) => (kind, Vec::new()),
        (Some(s), None) => {
            let kind = stage_agent(s, task_kind);
            let flags = stage_flags(&kind, s.model.as_deref(), s.effort.as_deref());
            (kind, flags)
        }
        (None, None) => (task_kind.clone(), Vec::new()),
    };
    // A run's file can name any agent: only one the factory runs launches.
    if !factory_supported(&kind) {
        return Err(format!("the {stage} stage's agent is not one the factory can run"));
    }
    Ok((kind, flags))
}

/// What Approve skill does when the skill changed since it was shown, by
/// what the skill is now ([`::factory::skill_to_review`]).
#[derive(Debug, PartialEq)]
pub(crate) enum StaleApproval {
    /// It is approved as it is now (changed back): verify can start.
    Retry,
    /// It needs approving as it is now: the run is held for that.
    Hold(::factory::SkillReview),
    /// It could not be read: the run stays as it is.
    Stay,
}

pub(crate) fn after_stale_approval(now: std::io::Result<Option<::factory::SkillReview>>) -> StaleApproval {
    match now {
        Ok(None) => StaleApproval::Retry,
        Ok(Some(review)) => StaleApproval::Hold(review),
        Err(_) => StaleApproval::Stay,
    }
}

/// Whether run `run` waits for its verification skill's approval
/// ([`Run::hold_for_skill`]): its verify stage is held, not yet started.
pub(crate) fn held_for_skill(run: &Run) -> bool {
    run.skill_review.is_some() && matches!(run.state, RunState::NeedsYou { .. })
}

/// Whether run `run`, following `bp`, is asked for its verification
/// skill's approval up front: its workflow verifies, it has not reached
/// its verify stage yet (a later verify re-run is the hold's), and it is
/// under way (not a split idea, whose items verify, nor an item still
/// waiting its turn, whose worktree is on another item's branch).
pub(crate) fn early_skill_due(bp: &Blueprint, run: &Run) -> bool {
    let Some(verify) = bp.verify_stage() else {
        return false;
    };
    let waiting_item = run.item.is_some() && matches!(run.state, RunState::Queued { .. } | RunState::Held { .. });
    // Once verify has been reached, a later verify re-run is the hold's.
    let verify_reached = run.attempts.iter().any(|a| a.stage == verify);
    !verify_reached
        && run.is_active()
        && !matches!(run.state, RunState::Split { .. })
        && !waiting_item
        && !held_for_skill(run)
}

/// The verification skill run `run` (on `bp`, in `worktree`) would be held
/// for when its verify stage starts ([`::factory::skill_to_review`] for repo
/// `key` in `store`), while it is asked up front ([`early_skill_due`]).
pub(crate) fn early_skill_review(
    bp: &Blueprint,
    run: &Run,
    worktree: &Path,
    store: &Path,
    key: &str,
) -> std::io::Result<Option<::factory::SkillReview>> {
    if !early_skill_due(bp, run) {
        return Ok(None);
    }
    ::factory::skill_to_review(worktree, store, key)
}

/// The skill run `run` (on `bp`) asks the owner to approve: the one its
/// verify stage is held for, else the one it is asked for up front
/// ([`early_skill_review`]).
pub(crate) fn run_skill_review(
    bp: &Blueprint,
    run: &Run,
    worktree: &Path,
    store: &Path,
    key: &str,
) -> std::io::Result<Option<::factory::SkillReview>> {
    if held_for_skill(run) {
        return Ok(run.skill_review.clone());
    }
    early_skill_review(bp, run, worktree, store, key)
}

/// The most of a skill's `SKILL.md` its approval card reads and shows (the
/// kept skill stops growing at 64 KB; a repo's own can be longer).
pub(crate) const SKILL_SHOWN_MAX: usize = 64 * 1024;

/// A verification skill a run asks the owner to approve, up front or held
/// at verify, with what its approval card shows ([`skill_ask`]). Worked out
/// off the UI thread as the board is read, and kept, by run id, until the
/// next read (`FactoryState::skill_asks`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SkillAsk {
    /// The repo key the skill is approved under.
    pub key: String,
    /// The run's worktree, where a repo's own skill is looked for.
    pub worktree: PathBuf,
    pub review: ::factory::SkillReview,
    /// The fingerprint approved for the skill's source when `diff` was
    /// worked out ([`::factory::approved_fingerprint`]): an approval made
    /// since, anywhere, works the diff out again ([`ask_reusable`]).
    pub base: Option<String>,
    /// What changed since the owner last approved this source's skill;
    /// `None` shows the whole skill (no approval to compare with, or
    /// nothing to show).
    pub diff: Option<::factory::SkillDiff>,
    /// The skill's `SKILL.md`, at most [`SKILL_SHOWN_MAX`] bytes of it.
    pub text: String,
    /// `text` is cut short.
    pub cut: bool,
    /// For a repo's own skill, the other files in its folder, which its
    /// approval covers too (relative paths, `/`-separated, sorted).
    pub files: Vec<String>,
    /// Why what is shown can't be approved: it could not be read, or it is
    /// not what `review` covers (it changed while it was read). Such an ask
    /// is never offered for approval nor kept for the next read.
    pub problem: Option<String>,
}

impl SkillAsk {
    /// Whether **Approve skill** may approve `review` from this ask: what
    /// it shows is what `review`'s fingerprint covers.
    pub(crate) fn approvable(&self) -> bool {
        self.problem.is_none()
    }
}

/// What an early **Approve skill** does, given the skill the card showed
/// (`shown`) and the run's ask now (`current`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EarlyApproval {
    /// Approve `shown`, exactly.
    Approve,
    /// The ask changed since it was drawn (another skill, or one that can't
    /// be approved): nothing is approved; the card shows it as it is now.
    Changed,
    /// Nothing is asked any more (approved elsewhere, or the run moved on).
    Gone,
}

pub(crate) fn early_approval(shown: &::factory::SkillReview, current: Option<&SkillAsk>) -> EarlyApproval {
    match current {
        None => EarlyApproval::Gone,
        Some(ask) if ask.review == *shown && ask.approvable() => EarlyApproval::Approve,
        Some(_) => EarlyApproval::Changed,
    }
}

/// What the approval card shows of `review`'s skill for repo `key` in
/// `store` (the run working in `worktree`), read in one pass
/// ([`::factory::shown_skill`]): what changed since the last approval, the
/// start of its `SKILL.md` and, for a repo's own skill, its folder's other
/// files; `base` is the fingerprint approved for its source as it is worked
/// out. A diff that cannot be worked out, or that shows nothing, gives way
/// to the whole skill. A skill that can't be read, or that is not what
/// `review` covers any more, gives an ask with a `problem` and nothing to
/// approve; so does a `review` that is not the skill verify would use
/// ([`::factory::verify_skill`]), whatever path it names.
pub(crate) fn skill_ask(
    store: &Path,
    key: &str,
    worktree: &Path,
    review: ::factory::SkillReview,
    base: Option<String>,
) -> SkillAsk {
    let mut ask = SkillAsk {
        key: key.to_string(),
        worktree: worktree.to_path_buf(),
        review,
        base,
        diff: None,
        text: String::new(),
        cut: false,
        files: Vec::new(),
        problem: None,
    };
    // Only the skill verify would be handed here, found afresh in the
    // worktree or the store: a review read from a run's record names a
    // path any process could have written there.
    match ::factory::verify_skill(worktree, store, key) {
        Some((source, path)) if source == ask.review.source && path == ask.review.path => {}
        Some(_) => {
            ask.problem = Some(format!(
                "the run names {}, which is not the verification skill its verify stage would use",
                ask.review.path.display()
            ));
            return ask;
        }
        None => {
            ask.problem = Some("no verification skill is there for its verify stage now".to_string());
            return ask;
        }
    }
    // Read in one pass, so what shows is what its fingerprint covers.
    let shown = match ::factory::shown_skill(store, key, &ask.review) {
        Ok(shown) => shown,
        Err(e) => {
            log::warn!("could not read the verification skill {} ({e})", ask.review.path.display());
            ask.problem = Some(format!("could not read it ({e})"));
            return ask;
        }
    };
    if shown.fingerprint != ask.review.fingerprint {
        ask.problem = Some("it changed while it was read; it is read again shortly".to_string());
        return ask;
    }
    ask.diff = shown
        .diff
        .filter(|d| !(d.added.is_empty() && d.removed.is_empty() && d.changed_files.is_empty()));
    (ask.text, ask.cut) = head_text(&shown.text, SKILL_SHOWN_MAX);
    ask.files = shown.files;
    ask
}

/// Whether `known`, an ask worked out by an earlier board read, still
/// holds for `review`'s skill for repo `key` in `worktree`, with `base` the
/// fingerprint approved for its source now: the same skill, no approval
/// since, and it read as that skill (an ask with a problem is read again).
pub(crate) fn ask_reusable(
    known: &SkillAsk,
    review: &::factory::SkillReview,
    key: &str,
    worktree: &Path,
    base: Option<&str>,
) -> bool {
    known.approvable()
        && known.review == *review
        && known.key == key
        && known.worktree == worktree
        && known.base.as_deref() == base
}

/// The first `max` bytes of `bytes` as text (a character cut in two left
/// out), and whether there was more.
pub(crate) fn head_text(bytes: &[u8], max: usize) -> (String, bool) {
    let cut = bytes.len() > max;
    let mut head = &bytes[..bytes.len().min(max)];
    if cut
        && let Err(e) = std::str::from_utf8(head)
        && e.error_len().is_none()
    {
        head = &head[..e.valid_up_to()];
    }
    (String::from_utf8_lossy(head).into_owned(), cut)
}

/// Whether `bp` has a review stage: an agent stage whose agent is `other`
/// (the built-in workflows review with the other agent).
pub(crate) fn has_review_stage(bp: &Blueprint) -> bool {
    bp.stages
        .values()
        .any(|s| !bp.is_foreman(s) && s.agent.as_deref() == Some("other"))
}

/// `bp` as a run that chose its review agent (`review`) follows it: every
/// `other` stage runs on `same` (the task's own agent, `task_kind`) or the
/// named agent. `None` keeps `other`. Applied to the run's own copy at
/// start, so the workflow is untouched and the run keeps its choice.
pub(crate) fn with_review_agent(bp: &Blueprint, task_kind: &AgentKind, review: Option<&str>) -> Blueprint {
    let mut bp = bp.clone();
    let Some(review) = review else {
        return bp;
    };
    let agent = match review {
        "same" => task_kind.as_str().to_string(),
        name => name.to_string(),
    };
    for stage in bp.stages.values_mut() {
        if stage.agent.as_deref() == Some("other") {
            stage.agent = Some(agent.clone());
        }
    }
    bp
}

/// The agent that runs `bp`'s stage `stage` on a task of `task_kind`; the
/// task's own for a stage the blueprint does not have.
pub(crate) fn stage_agent_named(bp: &Blueprint, stage: &str, task_kind: &AgentKind) -> AgentKind {
    bp.stage(stage)
        .map(|s| stage_agent(s, task_kind))
        .unwrap_or_else(|| task_kind.clone())
}

/// The agent attempt `a` of a run following `bp` on a task of `task_kind`
/// runs on: the one it moved to off an agent at its usage limit
/// ([`::factory::Run::switch_agent`]), else its stage's
/// ([`stage_agent_named`]).
pub(crate) fn attempt_agent(bp: &Blueprint, a: &::factory::StageAttempt, task_kind: &AgentKind) -> AgentKind {
    match &a.switch {
        Some(switch) => AgentKind::from(switch.to.as_str()),
        None => stage_agent_named(bp, &a.stage, task_kind),
    }
}

/// The agent (as `AgentKind::as_str` names it) queued run `run` of a task
/// of `task_kind` launches once it leaves the queue: that of the stage it
/// starts or resumes at ([`Run::waiting_stage`]), or of the attempt it
/// resumes ([`attempt_agent`]). `None` for a foreman stage, which launches
/// no agent.
pub(crate) fn queued_agent(run: &Run, bp: &Blueprint, task_kind: &AgentKind) -> Option<String> {
    let stage = run.waiting_stage(bp);
    if bp.stage(&stage).is_some_and(|s| bp.is_foreman(s)) {
        return None;
    }
    let kind = match run.current().filter(|a| a.result.is_none() && a.stage == stage) {
        Some(a) => attempt_agent(bp, a, task_kind),
        None => stage_agent_named(bp, &stage, task_kind),
    };
    Some(kind.as_str().to_string())
}

/// The agents a stage of `bp` whose agent hit a far-off usage limit could
/// move to, in order of choice, as `AgentKind::as_str` names them
/// ([`::factory::Run::limit_switch`] picks one): Claude Code, Codex, then
/// Pi, each that the factory can drive, can run unattended (for an
/// `unattended` workflow), is `installed` (and turned on in Settings), has
/// no custom launch command (`overridden`) and is not `held`: another run
/// waits out its limit, or is parked because it isn't signed in
/// ([`held_agents`]).
pub(crate) fn limit_switch_agents(
    bp: &Blueprint,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
    held: &std::collections::HashSet<String>,
) -> Vec<String> {
    let unattended = |kind: &AgentKind| agent_runtime::unattended_args(kind).is_some();
    switch_agents_with(bp, installed, overridden, held, &unattended)
}

/// [`limit_switch_agents`], with whether a kind has an unattended mode given.
fn switch_agents_with(
    bp: &Blueprint,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
    held: &std::collections::HashSet<String>,
    has_unattended: &dyn Fn(&AgentKind) -> bool,
) -> Vec<String> {
    [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Pi]
        .into_iter()
        .filter(factory_supported)
        .filter(|kind| bp.permissions != ::factory::Permissions::Unattended || has_unattended(kind))
        .filter(|kind| installed(kind) && !overridden(kind))
        .map(|kind| kind.as_str().to_string())
        .filter(|kind| !held.contains(kind))
        .collect()
}

/// The launch flags that set a stage's `model` and `effort` on an agent of
/// `kind`, passed through as written; none for a kind without them.
pub(crate) fn stage_flags(
    kind: &AgentKind,
    model: Option<&str>,
    effort: Option<&str>,
) -> Vec<String> {
    let pair = |flag: &str, value: String| [flag.to_string(), value];
    let (model, effort) = match kind {
        AgentKind::ClaudeCode => (
            model.map(|m| pair("--model", m.to_string())),
            effort.map(|e| pair("--effort", e.to_string())),
        ),
        // TOML strings, so a value stays one string whatever it holds.
        AgentKind::Codex => (
            model.map(|m| pair("-c", format!("model={}", agent_runtime::toml_basic_string(m)))),
            effort.map(|e| pair("-c", format!("model_reasoning_effort={}", agent_runtime::toml_basic_string(e)))),
        ),
        AgentKind::Pi => (
            model.map(|m| pair("--model", m.to_string())),
            effort.map(|e| pair("--thinking", e.to_string())),
        ),
        // `agy`'s model ids carry their effort, and it drops both flags
        // when they disagree: a model wins, the effort goes only alone.
        AgentKind::Antigravity => match model {
            Some(m) => (Some(pair("--model", m.to_string())), None),
            None => (None, effort.map(|e| pair("--effort", e.to_string()))),
        },
        _ => (None, None),
    };
    model.into_iter().chain(effort).flatten().collect()
}

/// How a stage of a workflow at `permissions` launches unattended: `None`
/// under `guarded`, which pre-trusts nothing and so never looks up `homes`.
/// The pre-trust it writes is noted in `ledger`.
pub(crate) fn stage_unattended(
    permissions: ::factory::Permissions,
    homes: impl FnOnce() -> Option<super::factory_trust::AgentHomes>,
    ledger: Option<PathBuf>,
) -> Option<super::state::Unattended> {
    match permissions {
        ::factory::Permissions::Guarded => None,
        ::factory::Permissions::Unattended => Some(super::state::Unattended { homes: homes(), ledger }),
    }
}

/// A factory run's `request` input: the brief's text, then its attached
/// `images` as the brief lists them, so every stage's prompt names them.
pub(crate) fn factory_request(brief: &str, images: &[PathBuf]) -> String {
    let section = worktrees::attached_images_section(images);
    if section.is_empty() {
        brief.to_string()
    } else {
        format!("{brief}\n\n{section}")
    }
}

/// Why `bp` cannot run on a task of `task_kind`: the first agent stage, in
/// running order, whose agent the factory cannot drive, cannot run
/// unattended (for an `unattended` workflow), is not `installed`, or has a
/// custom launch command (`overridden`). `None` when every one can.
pub(crate) fn workflow_refusal(
    bp: &Blueprint,
    task_kind: &AgentKind,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
) -> Option<String> {
    let unattended = |kind: &AgentKind| agent_runtime::unattended_args(kind).is_some();
    refusal_with(bp, task_kind, installed, overridden, &unattended)
}

/// [`workflow_refusal`], with whether a kind has an unattended mode given.
fn refusal_with(
    bp: &Blueprint,
    task_kind: &AgentKind,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
    has_unattended: &dyn Fn(&AgentKind) -> bool,
) -> Option<String> {
    bp.stage_order()
        .into_iter()
        .filter_map(|name| bp.stage(name))
        .filter(|stage| !bp.is_foreman(stage))
        .find_map(|stage| {
            let kind = stage_agent(stage, task_kind);
            let agent = agent_display(&kind);
            let name = &stage.name;
            if !factory_supported(&kind) {
                Some(format!("{name} needs {agent}, which the factory cannot run yet"))
            } else if bp.permissions == ::factory::Permissions::Unattended
                && !has_unattended(&kind)
            {
                Some(format!("{name} needs {agent}, which can't run unattended"))
            } else if !installed(&kind) {
                Some(format!("{name} needs {agent}, which isn't installed"))
            } else if overridden(&kind) {
                Some(format!(
                    "{name} needs {agent}, which the factory can't run with a custom launch command (Settings → Agents)"
                ))
            } else {
                None
            }
        })
}

/// The agent kinds the factory can give a stage turn
/// ([`agent_runtime::stage_opener`] is `Some` for exactly these).
pub(crate) fn factory_supported(kind: &AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::ClaudeCode | AgentKind::Codex | AgentKind::Pi | AgentKind::Antigravity
    )
}

/// The start dialog's approval ticks for a blueprint: every stage an agent
/// runs (not the foreman's own), in running order, with its saved mark.
pub(crate) fn approval_rows(bp: &Blueprint) -> Vec<(String, bool)> {
    bp.stage_order()
        .into_iter()
        .filter_map(|name| bp.stage(name))
        .filter(|stage| !bp.is_foreman(stage))
        .map(|stage| (stage.name.clone(), stage.approval))
        .collect()
}

/// Whether `stage` of `bp` always waits for the owner's approval: a split
/// stage's (the plan's) is locked on, so New Task shows its tick checked
/// and disabled.
pub(crate) fn approval_locked(bp: &Blueprint, stage: &str) -> bool {
    bp.stage(stage).is_some_and(|s| s.split.is_some())
}

/// Turn on, in a new run's `approvals`, every stage whose approval is
/// locked on ([`approval_locked`]), whatever the ticks said.
pub(crate) fn lock_split_approvals(bp: &Blueprint, approvals: &mut BTreeMap<String, bool>) {
    for stage in bp.stages.values().filter(|s| s.split.is_some()) {
        approvals.insert(stage.name.clone(), true);
    }
}

/// What a submit hands the run as its approvals. `None` when the submit is
/// refused (a factory run with an empty brief): the dialog stays open, so the
/// ticks are left in place for the next try.
pub(crate) fn take_submit_approvals(
    factory: bool,
    brief: &str,
    approvals: &mut BTreeMap<String, bool>,
) -> Option<BTreeMap<String, bool>> {
    if factory && brief.is_empty() {
        return None;
    }
    Some(std::mem::take(approvals))
}

/// The New Task dialog's screens: a factory run asks for its workflow
/// (and its approval ticks) on a second one; a plain task has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum NewTaskStep {
    /// Name, brief, branch, projects and "Run as factory".
    #[default]
    Details,
    /// The workflow picker and the approval ticks.
    Workflow,
}

/// What New Task's primary button (and Enter) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewTaskPrimary {
    /// Create the task (and start its run, when a factory run).
    Create,
    /// Go on to the workflow step.
    Next,
}

/// The step New Task draws: the workflow step only while a factory run
/// (`factory`: ticked and offered) is on.
pub(crate) fn shown_new_task_step(step: NewTaskStep, factory: bool) -> NewTaskStep {
    if factory { step } else { NewTaskStep::Details }
}

/// What the primary button does on `step`: **Next** on the first step of
/// a factory run, **Create** otherwise.
pub(crate) fn new_task_primary(step: NewTaskStep, factory: bool) -> NewTaskPrimary {
    match shown_new_task_step(step, factory) {
        NewTaskStep::Details if factory => NewTaskPrimary::Next,
        _ => NewTaskPrimary::Create,
    }
}

/// The step after **Next**: the workflow step, unless something stopped
/// it (a missing name or brief, a refused run), which keeps the first.
pub(crate) fn new_task_step_after_next(step: NewTaskStep, stopped: bool) -> NewTaskStep {
    if stopped { step } else { NewTaskStep::Workflow }
}

/// The step after **Back**, or after a Create stopped by a field of the
/// first step (the name, the brief): the first, everything typed kept.
pub(crate) fn new_task_step_back(_: NewTaskStep) -> NewTaskStep {
    NewTaskStep::Details
}

/// Whether New Task offers "Run as factory": one project, and a default
/// agent the factory can drive with its own launch command.
pub(crate) fn factory_offered(projects: usize, kind: Option<&AgentKind>, overridden: bool) -> bool {
    projects == 1 && kind.is_some_and(factory_supported) && !overridden
}

/// New Task's projects after a click on `name`. With a factory run on
/// (`single`) the list picks one project, since the factory runs
/// single-project tasks: the click makes `name` the only one. Otherwise it
/// ticks or unticks `name`, never unticking the last one.
pub(crate) fn repos_after_click(repos: &[String], name: &str, single: bool) -> Vec<String> {
    let included = repos.iter().any(|n| n == name);
    if single {
        return vec![name.to_string()];
    }
    if !included {
        return repos.iter().cloned().chain([name.to_string()]).collect();
    }
    if repos.len() <= 1 {
        return repos.to_vec();
    }
    repos.iter().filter(|n| *n != name).cloned().collect()
}

/// `run-` and the stamp's digits (the `T` of an ISO-8601 stamp kept).
pub(crate) fn new_run_id(stamp: &str) -> String {
    let digits: String = stamp
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'T')
        .collect();
    format!("run-{digits}")
}

/// For every non-archived single-member task, its newest run by
/// `(created_at, id)` unless that run completed, and every other run of the
/// task still active (queued, held, running, waiting), with the task's
/// slug. A chain counts as one: when any run of an idea's chain is kept,
/// the idea and every item are (a failed item a later one is held on, the
/// completed ones below it, a stopped idea whose newest run is an item),
/// and it is dropped only once the idea completed. A failed or waiting
/// run comes back too, so Retry survives a restart, and the queue is
/// rebuilt as the run files left it.
pub(crate) fn resumable_runs(tasks_root: &Path, tasks: &[worktrees::Task]) -> Vec<(String, Run)> {
    tasks
        .iter()
        .filter(|t| !t.archived && t.members.len() == 1)
        .flat_map(|t| {
            let runs = ::factory::load_runs(&::factory::runs_dir(tasks_root, &t.slug));
            // A chain (an idea and its items) is kept or dropped whole: by
            // its root, the idea, which completes only once every item has.
            let completed = |root: &str| {
                runs.iter()
                    .find(|r| r.id == root)
                    .is_some_and(|r| r.state == RunState::Completed)
            };
            let newest = runs
                .iter()
                .max_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)))
                .map(|run| chain_root(run).to_string())
                .filter(|root| !completed(root));
            let kept: std::collections::HashSet<String> = runs
                .iter()
                .filter(|run| run.is_active())
                .map(|run| chain_root(run).to_string())
                .chain(newest)
                .collect();
            let members: std::collections::HashSet<String> = runs
                .iter()
                .filter(|run| chain_member_kept(run, &runs))
                .map(|run| run.id.clone())
                .collect();
            runs.into_iter()
                .filter(move |run| kept.contains(chain_root(run)) && members.contains(&run.id))
                .map(|run| (t.slug.clone(), run))
        })
        .collect()
}

/// Split `idea`, whose plan was just approved ([`Step::Split`]), into its
/// item runs ([`Run::split`]): ids from [`item_run_id`], and each item's
/// `base` input the branch its PR is based on ([`base_ref`], the task's on
/// `task_branch`, `default_ref` for item 1). `Err`: the plan could not be
/// split, and `idea` failed at its plan stage with that reason.
pub(crate) fn split_idea(
    idea: &mut Run,
    bp: &Blueprint,
    now: &str,
    task_branch: &str,
    default_ref: &str,
) -> Result<Vec<Run>, String> {
    let id = idea.id.clone();
    let mut items = idea.split(bp, now, &|k| item_run_id(&id, k))?;
    for item in &mut items {
        item.base = Some(base_ref(item.item, task_branch, default_ref));
    }
    Ok(items)
}

/// Write each of `items` (an idea's new item runs) to `runs_dir` with a
/// copy of the idea's workflow `bp` as its snapshot, the snapshot first so
/// no item is ever read without one.
pub(crate) fn save_chain_items(
    runs_dir: &Path,
    bp: &Blueprint,
    items: &[Run],
) -> std::io::Result<()> {
    for item in items {
        ::factory::save_blueprint_snapshot(runs_dir, &item.id, bp)?;
        ::factory::save_run(runs_dir, item)?;
    }
    Ok(())
}

/// Whether any attempt of a run in `root` whose stage tabs' "agent
/// finished" alerts are muted ([`finished_alert_muted`]) ran in tab
/// `tab_id`. Every attempt, not only the current one: an agent's end of
/// turn can arrive after its run has moved on. Once the run has been over
/// for [`FINISHED_ALERT_GRACE`], its tabs are ordinary agent tabs again.
fn owns_tab<'a>(
    runs: impl IntoIterator<Item = &'a LiveRun>,
    root: &Path,
    tab_id: Option<u64>,
) -> bool {
    let Some(tab_id) = tab_id else {
        return false;
    };
    let now = Instant::now();
    runs.into_iter()
        .filter(|l| l.cwd == root && finished_alert_muted(l.run.is_active(), l.ended_at, now))
        .any(|l| l.run.attempts.iter().any(|a| a.tab_id == Some(tab_id)))
}

/// Whether a stage tab's "agent finished" alert is muted: while its run is
/// active, and for [`FINISHED_ALERT_GRACE`] after this instance saw it end
/// (`ended_at`), since the agent's turn often ends just after the result
/// that ended the run.
fn finished_alert_muted(active: bool, ended_at: Option<Instant>, now: Instant) -> bool {
    active || ended_at.is_some_and(|at| now.saturating_duration_since(at) < FINISHED_ALERT_GRACE)
}

/// Whether tab `tab_id` under `root` ran an attempt of one of `runs` that is
/// finished: its agent's state no longer says anything about the task.
fn finished_tab<'a>(
    runs: impl IntoIterator<Item = &'a LiveRun>,
    root: &Path,
    tab_id: Option<u64>,
) -> bool {
    let Some(tab_id) = tab_id else {
        return false;
    };
    runs.into_iter().filter(|l| l.cwd == root).any(|l| {
        (0..l.run.attempts.len())
            .any(|i| l.run.attempts[i].tab_id == Some(tab_id) && attempt_tab_finished(&l.run, i))
    })
}

/// The title of every tab `run`'s attempts opened, by tab id:
/// `<agent> · <stage>`, the agent the attempt runs on in `bp` on a task of
/// `task_kind` ([`attempt_agent`]), ticked once the attempt is finished.
fn stage_tab_titles(run: &Run, bp: &Blueprint, task_kind: &AgentKind) -> Vec<(u64, String)> {
    run.attempts
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let tab = a.tab_id?;
            let label = agent_short_name(&attempt_agent(bp, a, task_kind));
            Some((
                tab,
                stage_tab_title(&label, &a.stage, attempt_tab_finished(run, i)),
            ))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StallAction {
    Wait,
    Nudge,
    Park,
}

/// What to do about a stage agent idle for `idle_for` with no result,
/// already nudged `nudges` times.
pub(crate) fn stall_action(idle_for: Duration, nudges: u32) -> StallAction {
    if idle_for < STALL_AFTER {
        StallAction::Wait
    } else if nudges == 0 {
        StallAction::Nudge
    } else {
        StallAction::Park
    }
}

/// Whether a stage agent that has not reported any state `since_launch`
/// after its tab opened should be given up on.
pub(crate) fn startup_action(since_launch: Duration, reported_any_state: bool) -> bool {
    !reported_any_state && since_launch >= STARTUP_TIMEOUT
}

/// What one tick saw of a running stage, for [`tick_decision`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TickView {
    /// The probe read the result file this tick (valid or not).
    pub probed: bool,
    pub tab_open: bool,
    /// A result file with something in it exists, not yet read: it may
    /// still be being written.
    pub result_pending: bool,
    /// The stage's tab has an agent record of its own now.
    pub reported: bool,
    /// It had one earlier in this attempt.
    pub reported_before: bool,
    /// Since the tab opened (or the run reloaded), while nothing reported.
    pub launched_for: Option<Duration>,
    /// The run was reloaded at startup; see [`LiveRun::reloaded`].
    pub reloaded: bool,
    /// How long the agent has sat idle with no result; `None` when not idle.
    pub idle_for: Option<Duration>,
    pub nudges: u32,
    /// The user paused the stage's agent: its idling is theirs, not a stall.
    pub paused: bool,
    /// The agent's state signal; `None` before it reports one.
    pub signal: Option<AgentState>,
    /// How long a running agent has shown no hook activity and no change
    /// of a readable screen.
    pub quiet_for: Option<Duration>,
    /// How long the agent has been waiting (on the same screen, while it
    /// can be read).
    pub waiting_for: Option<Duration>,
    /// How long distinct reads have shown its screen unchanged; `None`
    /// while it cannot be read.
    pub still_for: Option<Duration>,
    /// What the agent's table read on its screen this tick.
    pub screen: Option<StopKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TickDecision {
    /// Apply what the probe read.
    Apply,
    Park(StallCause),
    /// The agent stopped for this reason, read from its screen (or, waiting
    /// or quiet too long on an unrecognised one, `Unknown`).
    Stopped(StopKind),
    Nudge,
    Wait,
}

/// What a running stage's tick does, in order: a result read wins; a
/// result still being written is waited for; then a closed tab, an agent
/// whose record went away, a stop its screen explains ([`screen_stop`]), an
/// agent that never reported, and then by its signal: a waiting (or quiet)
/// agent is never typed into and parks after [`UNKNOWN_WAIT_PARK`] on an
/// unrecognised screen; an idle one waits, is nudged once (only once its
/// screen is read; unread for [`UNKNOWN_WAIT_PARK`] more, it parks), then
/// parks. A
/// paused agent is waited out: it is never nudged or parked for its screen
/// or its idling, though a closed tab or an exited agent still parks the
/// run.
pub(crate) fn tick_decision(v: &TickView) -> TickDecision {
    if v.probed {
        return TickDecision::Apply;
    }
    if v.result_pending {
        return TickDecision::Wait;
    }
    if !v.tab_open {
        return TickDecision::Park(StallCause::TabClosed);
    }
    if v.reported_before && !v.reported {
        return TickDecision::Park(StallCause::Exited);
    }
    if !v.paused
        && let Some(kind) = screen_stop(v)
    {
        return TickDecision::Stopped(kind);
    }
    if let Some(since) = v.launched_for {
        if v.reloaded && !v.reported && since >= RELOAD_GRACE {
            return TickDecision::Park(StallCause::Exited);
        }
        if !v.reloaded && startup_action(since, v.reported) {
            return TickDecision::Park(StallCause::NotStarted);
        }
    }
    if v.paused {
        return TickDecision::Wait;
    }
    // Waiting (on a still screen), or running but quiet, on something the
    // table did not recognise: never a nudge, which could pick a menu
    // option.
    let waited = match v.signal {
        Some(AgentState::Waiting) => Some(v.waiting_for.unwrap_or_default()),
        Some(AgentState::Running | AgentState::Unknown) => {
            v.quiet_for.filter(|&q| q >= QUIET_AFTER)
        }
        _ => None,
    };
    if let Some(waited) = waited {
        return if waited >= UNKNOWN_WAIT_PARK {
            TickDecision::Stopped(StopKind::Unknown)
        } else {
            TickDecision::Wait
        };
    }
    match v.idle_for.map(|idle| (idle, stall_action(idle, v.nudges))) {
        Some((_, StallAction::Nudge)) if v.still_for.is_some() => TickDecision::Nudge,
        // Nothing is typed into a screen that was not read; one unread
        // for long parks rather than waiting all night.
        Some((idle, StallAction::Nudge)) if idle >= STALL_AFTER + UNKNOWN_WAIT_PARK => {
            TickDecision::Park(StallCause::NoResult)
        }
        Some((_, StallAction::Nudge | StallAction::Wait)) | None => TickDecision::Wait,
        Some((_, StallAction::Park)) => TickDecision::Park(StallCause::NoResult),
    }
}

/// The stop `v`'s screen explains, when the screen may be trusted: the
/// agent is idle; it is waiting on a screen distinct reads have shown still
/// for [`WAITING_SETTLE`] (an allowed command's output moves it); it never
/// reported (after [`UNREPORTED_READ_AFTER`], so a reloaded run's record
/// can arrive); or it reports running, or a state this build does not
/// know, but has been quiet for [`QUIET_AFTER`]. A working agent's screen
/// is never read, so text quoted in its output parks nothing. `Unknown` is
/// left to the wait clock.
fn screen_stop(v: &TickView) -> Option<StopKind> {
    let readable = match v.signal {
        Some(AgentState::Running | AgentState::Unknown) => {
            v.quiet_for.is_some_and(|q| q >= QUIET_AFTER)
        }
        Some(AgentState::Waiting) => v.still_for.is_some_and(|w| w >= WAITING_SETTLE),
        Some(AgentState::Idle) => true,
        None => v
            .launched_for
            .is_none_or(|since| since >= UNREPORTED_READ_AFTER),
    };
    v.screen.filter(|&kind| readable && kind != StopKind::Unknown)
}

/// Whether a stalled stage's agent is back at work, so its run is running
/// again: its tab is open and its agent reports working.
pub(crate) fn stalled_agent_back(tab_open: bool, state: Option<AgentState>) -> bool {
    tab_open && state == Some(AgentState::Running)
}

/// Whether a limited run's agent, whose `state` it reports, was continued
/// by the owner: its record `changed` since the limit, its tab is open, and
/// it works, or reports a state this build does not know (which only the
/// record's change makes news).
pub(crate) fn limit_back(changed: bool, tab_open: bool, state: Option<AgentState>) -> bool {
    changed
        && tab_open
        && matches!(state, Some(AgentState::Running | AgentState::Unknown))
}

/// Now as an RFC 3339 stamp (`2026-11-29T15:01:00Z`), which the limit calls
/// ([`Run::limited`], [`Run::continue_after_limit`], [`Run::limit_again`])
/// compare. Every other stamp of a run stays in epoch seconds.
pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// How long past due a usage limit that resets at `until` (RFC 3339) is at
/// `now`: due [`LIMIT_SLACK`] after the reset; `None` before. A reset that
/// cannot be read is due at once.
pub(crate) fn limit_due(until: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    let Ok(until) = chrono::DateTime::parse_from_rfc3339(until) else {
        return Some(Duration::ZERO);
    };
    let due = until.with_timezone(&chrono::Utc)
        + chrono::TimeDelta::from_std(LIMIT_SLACK).unwrap_or_default();
    (now >= due).then(|| (now - due).to_std().unwrap_or_default())
}

/// How long this session has seen `wait`'s limit, which resets at `until`
/// (see [`limit_due`]), as due at `at` (`now` on the wall clock); `None`
/// while it is not. The first tick that sees it due (a restart long after
/// the reset too) starts the clock.
pub(crate) fn limit_due_for(
    wait: &mut LimitWait,
    until: &str,
    now: chrono::DateTime<chrono::Utc>,
    at: Instant,
) -> Option<Duration> {
    if !wait.now && limit_due(until, now).is_none() {
        return None;
    }
    Some(at.saturating_duration_since(*wait.due_since.get_or_insert(at)))
}

/// What the tick knows of a limited run (see [`limit_decision`]).
#[derive(Debug, Clone)]
pub(crate) struct LimitView {
    /// The probe read the stage's result: its agent was continued in its
    /// tab by the user, and finished.
    pub probed: bool,
    /// Its agent's record changed since the limit, and it reports running:
    /// the owner continued it in its tab.
    pub back: bool,
    /// Keys are on their way, or the agent is being checked
    /// ([`LimitWait::busy`]).
    pub busy: bool,
    /// How long this session has seen the limit due ([`limit_due_for`]);
    /// `None` while it is not.
    pub due_for: Option<Duration>,
    /// The attempt's tab is open.
    pub tab_open: bool,
    /// The agent's own record went away after it had one: it exited.
    pub gone: bool,
    /// A limit menu's option typed without Enter, and how long ago.
    pub picked: Option<(u32, Duration)>,
    /// What its screen shows ([`reset_screen`]), read after the last keys
    /// sent; `None` while there is no such read.
    pub screen: Option<ResetScreen>,
    /// Its agent's signal.
    pub signal: Option<AgentState>,
    /// How long distinct reads have shown its screen unchanged
    /// ([`ScreenWatch::still_for`]); `None` while it cannot be read.
    pub still_for: Option<Duration>,
    /// Its screen was seen to change from the read before
    /// ([`ScreenWatch::moved`]).
    pub moved: bool,
    /// A slot under the cap is free for it to continue in, in its turn
    /// ([`limit_continues`]).
    pub slot_free: bool,
}

/// Whether keys may go to a limited agent showing `v`'s screen: an agent
/// that reports working, a state this build does not know, or nothing yet,
/// is typed to only once its screen has held still for [`WAITING_SETTLE`]. One seen to
/// move meanwhile has been continued, by the owner or itself: `None`, and
/// it is taken as continued with nothing typed. A first read, not known to
/// have moved, is waited on: `Some(false)`.
fn limit_typing(v: &LimitView) -> Option<bool> {
    // No signal yet (a reloaded run's record arrives a little after
    // startup) may be a working agent too.
    let working = matches!(v.signal, Some(AgentState::Running | AgentState::Unknown) | None);
    match v.still_for {
        _ if !working => Some(true),
        Some(still) if still >= WAITING_SETTLE => Some(true),
        _ if v.moved => None,
        _ => Some(false),
    }
}

/// What is sent to a limited run's agent; each is sent only once the agent
/// is seen alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LimitSend {
    /// A line and Enter: `continue`, as a nudge types.
    Line(String),
    /// A limit menu option's number, without Enter: a menu that confirms
    /// on the digit gets no stray Enter.
    Pick(u32),
    /// Enter alone, for a menu that still shows the option picked.
    Enter,
    /// Nothing: the screen could not be read, so only whether the agent is
    /// still there is checked.
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LimitDecision {
    /// Continue, then apply what the probe read.
    Apply,
    Wait,
    /// Continue, typing nothing: the owner continued the agent, or the
    /// menu option picked was taken.
    Continue,
    /// The agent's tab or process is gone: a fresh attempt of the stage.
    Fresh,
    /// Send this to the agent, then go on as [`limit_outcome`] says.
    Send(LimitSend),
    /// Park with [`limit_note`]: the limit menu offers no way to wait.
    ParkLimit,
    /// Continue, then park on what the screen shows instead of the limit.
    Stopped(StopCause),
}

/// What a limited run's tick does, in order: a result read wins; nothing
/// happens while keys are on their way; an agent the owner continued is
/// continued, due or not; nothing more before the limit is due; then a
/// gone tab or agent gets a fresh attempt; then by its screen, which must
/// have been read: nothing is typed into a screen that was not, and one
/// unread for [`LIMIT_READ_WAIT`] has its agent checked. Nothing is typed
/// into a working agent whose screen moves ([`limit_typing`]), nor into one
/// that shows nothing the table knows; and nothing is sent until a slot
/// under the cap is free for it ([`LimitView::slot_free`]).
pub(crate) fn limit_decision(v: &LimitView) -> LimitDecision {
    if v.probed {
        return LimitDecision::Apply;
    }
    if v.busy {
        return LimitDecision::Wait;
    }
    if v.back {
        return LimitDecision::Continue;
    }
    let Some(due_for) = v.due_for else {
        return LimitDecision::Wait;
    };
    if !v.tab_open || v.gone {
        return LimitDecision::Fresh;
    }
    // Keys typed into a screen that holds still; a moving one was
    // continued.
    let typed = |send: LimitSend| match limit_typing(v) {
        Some(true) => LimitDecision::Send(send),
        Some(false) => LimitDecision::Wait,
        None => LimitDecision::Continue,
    };
    if let Some((n, since)) = v.picked {
        return match &v.screen {
            Some(ResetScreen::Pick(shown)) if *shown == n => typed(LimitSend::Enter),
            Some(_) => LimitDecision::Continue,
            None if since >= LIMIT_READ_WAIT => LimitDecision::Continue,
            None => LimitDecision::Wait,
        };
    }
    let working = matches!(
        v.signal,
        Some(AgentState::Running | AgentState::Unknown | AgentState::Waiting)
    );
    let decision = match &v.screen {
        None if due_for >= LIMIT_READ_WAIT => LimitDecision::Send(LimitSend::Check),
        None => LimitDecision::Wait,
        Some(ResetScreen::Pick(n)) => typed(LimitSend::Pick(*n)),
        Some(ResetScreen::Plain) => typed(LimitSend::Line("continue".into())),
        // The limit is gone from a working (or waiting) agent's screen: it
        // was continued, and what it waits on now is the usual tick's.
        Some(ResetScreen::Unmatched) if working => LimitDecision::Continue,
        Some(ResetScreen::Unmatched) => typed(LimitSend::Line("continue".into())),
        Some(ResetScreen::NoFit) => LimitDecision::ParkLimit,
        Some(ResetScreen::Stopped(cause)) => LimitDecision::Stopped(cause.clone()),
    };
    match decision {
        LimitDecision::Send(_) if !v.slot_free => LimitDecision::Wait,
        decision => decision,
    }
}

/// How sending to a limited run's agent came out ([`limit_outcome`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LimitOutcome {
    /// It is running its stage again.
    Continue,
    /// Its menu option was typed; a later read decides on Enter.
    Picked(u32),
    /// Its agent is gone: a fresh attempt.
    Fresh,
    /// The send could not be confirmed: try again on a later tick.
    Retry,
    /// Continue, then park on an unknown wait: its screen could not be
    /// read and its agent is there.
    ParkUnread,
    /// Continue, then park with [`type_failed_note`]: a second send could
    /// not be confirmed either.
    ParkUntyped,
}

/// How many sends to a limited run's agent that cannot be confirmed are
/// tried before it parks.
const LIMIT_SENDS: u32 = 2;

/// What sending `sent` to a limited run's agent, which [`delivered`] came
/// to `outcome`, leads to, kept in `wait` (at `at`). Only an agent seen
/// gone (`Some(false)`, its tmux session missing too) starts over.
pub(crate) fn limit_outcome(
    wait: &mut LimitWait,
    sent: &LimitSend,
    outcome: Option<bool>,
    at: Instant,
) -> LimitOutcome {
    wait.busy = false;
    match (outcome, sent) {
        (Some(false), _) => LimitOutcome::Fresh,
        (_, LimitSend::Check) => LimitOutcome::ParkUnread,
        (Some(true), LimitSend::Pick(n)) => {
            wait.picked = Some((*n, at));
            LimitOutcome::Picked(*n)
        }
        (Some(true), _) => LimitOutcome::Continue,
        (None, _) => {
            wait.failed_sends += 1;
            if wait.failed_sends >= LIMIT_SENDS {
                LimitOutcome::ParkUntyped
            } else {
                LimitOutcome::Retry
            }
        }
    }
}

/// How many usage limits in a row a run waits out; the next parks it.
const LIMITS_WAITED: u32 = 2;

/// Running `run`'s `agent` hit its usage limit at `now` (RFC 3339), which
/// resets at `until`: it waits ([`Run::limited`]), and `None`; or, the
/// third limit in a row, it stays running for the caller to park with the
/// note returned. In a row: with no result applied between them
/// ([`Run::limit_streak`]), however long after the continue the limit
/// showed or was seen (a quiet agent's screen is read only after 10
/// minutes).
pub(crate) fn limit_or_park(
    run: &mut Run,
    agent: &AgentKind,
    until: &str,
    now: &str,
) -> Option<String> {
    if run.limit_streak >= LIMITS_WAITED {
        // The fixed copy, `Needs you · <agent> is still at its usage
        // limit`, is assembled from two parts: this note, shown under the
        // parked run's Needs you group and state pill.
        return Some(limit_note(&agent_display(agent)));
    }
    run.limited(agent.as_str(), until, now);
    None
}

/// The note shown when task `task`'s `stage` moves from agent `from`, at
/// its usage limit, to `to` ([`Run::switch_agent`]).
pub(crate) fn limit_switch_note(task: &str, stage: &str, from: &AgentKind, to: &AgentKind) -> String {
    format!(
        "‘{task}’: {stage} switched to {}. {} is at its usage limit.",
        agent_display(to),
        agent_display(from)
    )
}

/// Continue limited `live`: it is running its stage again
/// ([`Run::continue_after_limit`]), its clocks start over, and what its
/// screen shows now is stale. `false`, changing nothing, unless limited.
fn limit_continued(live: &mut LiveRun) -> bool {
    if !matches!(live.run.state, RunState::Limited { .. }) {
        return false;
    }
    live.run.continue_after_limit(&now_rfc3339());
    live.limit = LimitWait::default();
    live.idle_since = None;
    live.launched_at = None;
    live.watch.resumed();
    true
}

/// Start limited `live`'s stage over in a fresh attempt, as Retry does:
/// the attempt count before it, and the step.
fn limit_fresh(live: &mut LiveRun, now: &str) -> (usize, Step) {
    live.limit = LimitWait::default();
    let before = live.run.attempts.len();
    (before, live.run.retry(&live.blueprint, None, now))
}

/// The runs this instance drives whose task is still listed and not
/// archived. A run another instance drives is only a snapshot here, and an
/// archived task's is history. Only these hold an agent's queue
/// ([`holding_runs`]) or keep the Mac awake ([`factory_wants_awake`]).
fn driven_runs<'a>(
    runs: impl IntoIterator<Item = &'a LiveRun>,
    tasks: &[worktrees::Task],
) -> Vec<&'a Run> {
    runs.into_iter()
        .filter(|l| l.held())
        .filter(|l| tasks.iter().any(|t| t.id == l.run.task_id && !t.archived))
        .map(|l| &l.run)
        .collect()
}

/// The runs whose limit or login park holds their agent's queue
/// ([`held_agents`]): the [`driven_runs`].
fn holding_runs<'a>(
    runs: impl IntoIterator<Item = &'a LiveRun>,
    tasks: &[worktrees::Task],
) -> Vec<&'a Run> {
    driven_runs(runs, tasks)
}

/// Whether a nudge (the user's, or one sent again) may type into a stage's
/// agent whose signal is `state`: only an idle one whose screen is
/// `readable`. A waiting agent sits at a prompt or menu, where the line
/// could pick an option; a working one needs no reminder; and a screen
/// that was not read may show a login or prompt the table would park on.
pub(crate) fn nudge_ready(state: Option<AgentState>, readable: bool) -> bool {
    state == Some(AgentState::Idle) && readable
}

/// Whether `path` is a file with something in it. An empty result file is
/// no result: the probe skips it too.
fn has_content(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

/// Text typed into an agent's terminal: one line, so Enter submits it whole.
pub(crate) fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

/// The one line typed after a rejected result. Only paths the app built,
/// never the agent's own text: the tab may be a shell by the time it lands.
fn correction_line(correction_path: &Path, result_path: &Path) -> String {
    format!(
        "Your openOrchestra factory result was not accepted. Read {} for why, then write the corrected result to {}.",
        correction_path.display(),
        result_path.display()
    )
}

/// The one line typed after the user answers an agent's question. Like
/// [`correction_line`], it names only paths the app built: the answer
/// itself is in `answer_path`.
fn answer_line(answer_path: &Path, result_path: &Path) -> String {
    format!(
        "Your question was answered. Read {}, then carry on and write your result to {}.",
        answer_path.display(),
        result_path.display()
    )
}

/// The one line typed to nudge a stage's agent that sat idle with no
/// result, by the tick or the user. It names only paths the app built.
pub(crate) fn nudge_line(result: &Path, prompt: &Path) -> String {
    format!(
        "You have not written your openOrchestra factory result yet. When this stage is done, write it to {} as described in {}.",
        result.display(),
        prompt.display()
    )
}

/// The one line typed when the user resumes a paused stage's agent. It
/// names only paths the app built.
pub(crate) fn resume_line(result: &Path, prompt: &Path) -> String {
    format!(
        "Carry on with this openOrchestra factory stage. When it is done, write your result to {} as described in {}.",
        result.display(),
        prompt.display()
    )
}

/// Write the user's answer to `answer_path` exactly as they wrote it, in
/// the stage folder without following a link ([`::factory::write_stage_file`]).
fn write_answer(answer_path: &Path, text: &str) -> std::io::Result<()> {
    ::factory::write_stage_file(answer_path, text.as_bytes())
}

/// What to do when the agent a line was about to be typed to is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GoneAction {
    /// Park the run.
    Stall(StallCause),
    /// The line was the user's answer: give it to a fresh attempt instead,
    /// first closing the old attempt's tab when its agent may still run.
    AnswerFresh { close_tab: bool },
}

/// What typing a line to an agent came to: `Some(true)` only when it was
/// running (`alive`) and the line was `sent`. A send that failed is no
/// evidence either way (`None`), like an agent that could not be checked.
fn delivered(alive: Option<bool>, sent: bool) -> Option<bool> {
    match alive {
        Some(true) if !sent => None,
        alive => alive,
    }
}

/// Why a send to a stage's agent failed, for [`type_failed_note`]: its
/// agent was there, and tmux did not take the keys.
const SEND_FAILED: &str = "tmux did not take the keys";

/// A line to a stage's agent (a nudge, correction or resume) whose send
/// failed, kept to be sent once more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resend {
    text: String,
    /// The line is a nudge, already counted on the attempt.
    nudge: bool,
    /// How many attempts the run had when the send failed.
    attempt: usize,
    /// The second send is on its way.
    sending: bool,
}

/// What a failed send leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendFailed {
    /// Try again on the next tick.
    Retry,
    /// It failed twice: park the run with [`type_failed_note`].
    Park,
}

/// The send of `text` to a run's agent, on its `attempt`th attempt,
/// failed: the first failure is kept for [`resend_due`]; one while that
/// second send was out parks the run.
pub(crate) fn send_failed(slot: &mut Option<Resend>, text: String, nudge: bool, attempt: usize) -> SendFailed {
    if slot.take().is_some_and(|r| r.attempt == attempt) {
        return SendFailed::Park;
    }
    *slot = Some(Resend { text, nudge, attempt, sending: false });
    SendFailed::Retry
}

/// The line to send again at this tick, once: none while its second send
/// is out, and a line of another attempt, or of a run no longer running, is
/// dropped. It is held, to go at a later tick, while its agent (whose
/// signal is `state`, its screen `readable` or not) may not be typed to: a
/// waiting agent never, as its prompt or menu could take the line; and a
/// nudge only as [`nudge_ready`] allows.
pub(crate) fn resend_due(
    slot: &mut Option<Resend>,
    running: bool,
    attempt: usize,
    state: Option<AgentState>,
    readable: bool,
) -> Option<(String, bool)> {
    let resend = slot.as_mut()?;
    if !running || resend.attempt != attempt {
        *slot = None;
        return None;
    }
    let held = state == Some(AgentState::Waiting)
        || (resend.nudge && !nudge_ready(state, readable));
    if resend.sending || held {
        return None;
    }
    resend.sending = true;
    Some((resend.text.clone(), resend.nudge))
}

/// [`GoneAction`] for an agent that is gone (`alive` `Some(false)`) or could
/// not be checked (`None`), while an answer was (`typing_answer`) or was not
/// being typed.
fn gone_step(typing_answer: Option<&str>, alive: Option<bool>) -> GoneAction {
    match (typing_answer, alive) {
        (Some(_), alive) => GoneAction::AnswerFresh {
            close_tab: alive.is_none(),
        },
        (None, Some(false)) => GoneAction::Stall(StallCause::Exited),
        (None, _) => GoneAction::Stall(StallCause::Unreachable),
    }
}

/// Take back the nudge counted on `run`'s current attempt when its line
/// never reached the agent, so the record shows only nudges it was sent.
fn take_back_nudge(run: &mut Run) {
    if let Some(cur) = run.current_mut() {
        cur.nudges = cur.nudges.saturating_sub(1);
    }
}

/// The note for a nudge to run `task`'s `stage` agent that was not sent:
/// the agent is gone (`alive` `Some(false)`) or could not be checked.
fn nudge_gone_note(task: &str, stage: &str, alive: Option<bool>) -> String {
    match alive {
        Some(false) => format!(
            "‘{task}’: the {stage} agent isn't running, so the nudge was not sent. Use Retry stage."
        ),
        _ => format!(
            "‘{task}’: openOrchestra could not tell whether the {stage} agent is running, so the nudge was not sent."
        ),
    }
}

/// The note for the handoff's draft PR at `url`: the user may have stopped
/// the run while the push was in flight.
fn handoff_note(task: &str, url: &str, stopped: bool) -> String {
    if stopped {
        format!("‘{task}’: stopped, but its draft PR had already been opened: {url}")
    } else {
        format!("‘{task}’: draft PR opened: {url}")
    }
}

/// What this instance has seen of a running stage's agent: nothing for a
/// run another instance drives (`held` false) or an attempt with no agent
/// tab (a foreman stage, or before its tab opens); starting until the
/// agent reports (`seen_record`); then quiet for `idle_for`, or working.
fn agent_watch(
    held: bool,
    has_tab: bool,
    seen_record: bool,
    idle_for: Option<Duration>,
) -> Option<AgentWatch> {
    if !held || !has_tab {
        return None;
    }
    Some(match idle_for {
        _ if !seen_record => AgentWatch::Starting,
        Some(d) => AgentWatch::Quiet(d),
        None => AgentWatch::Working,
    })
}

/// Whether a running stage's agent can take Escape: it has reported
/// (`seen_record`; Escape at a folder-trust prompt exits Claude Code) and
/// no answer is being typed into it (Escape could wipe the answer's line).
fn pause_ready(seen_record: bool, typing_answer: Option<&str>) -> bool {
    seen_record && typing_answer.is_none()
}

/// Whether a failed run is worth a note and a notification. A run the user
/// stopped is not: they just did it. It still lists as Failed and retries.
fn failure_alert(run: &Run) -> bool {
    !run.is_stopped()
}

/// The running attempt's stage folder files: `(prompt_path, result_path)`.
fn attempt_paths(live: &LiveRun) -> Option<(PathBuf, PathBuf)> {
    let cur = live.run.current()?;
    let dir = ::factory::stage_dir(&live.cwd, &live.run.id, &cur.stage, cur.attempt);
    Some((dir.join("prompt.md"), dir.join("result.json")))
}

pub(crate) fn run_stage(run: &Run) -> String {
    match &run.state {
        RunState::Running { stage }
        | RunState::AwaitingApproval { stage }
        | RunState::NeedsYou { stage, .. }
        | RunState::Limited { stage, .. }
        | RunState::Failed { stage, .. } => stage.clone(),
        RunState::Completed
        | RunState::Split { .. }
        | RunState::Queued { .. }
        | RunState::Held { .. } => run.current().map(|a| a.stage.clone()).unwrap_or_default(),
    }
}

/// The button on a task's factory run bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FactoryBarAction {
    None,
    Approve,
    Retry,
    /// The agent asked a question: open the Factory view on the run, its
    /// answer box focused.
    Answer,
    /// The stage awaits approval with open questions, or is an idea's plan:
    /// open the Factory view on the run's stage record, where they are
    /// answered or the plan is split or built as one.
    Review,
}

/// The id of the newest of `runs` of `task_id`; for a split idea, the item
/// it is on ([`chain_current`]).
fn newest_run_id<'a>(runs: impl IntoIterator<Item = &'a Run>, task_id: &str) -> Option<String> {
    let runs: Vec<&Run> = runs.into_iter().filter(|r| r.task_id == task_id).collect();
    let newest = runs
        .iter()
        .copied()
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)))?;
    Some(chain_current(&runs, newest).id.clone())
}

/// Whether `run` is running a stage, as the Factory view says: `Running`
/// and not paused. An agent stage between turns, a foreman stage and a CI
/// watch all count; a run that is paused, waits out a usage limit, waits
/// on you, is queued or is over does not.
pub(crate) fn shows_running(run: &Run) -> bool {
    matches!(run.state, RunState::Running { .. }) && !run.paused
}

/// The run bar's one line and its button; `None` for a completed run,
/// which gets no bar. A run another instance drives (`held` false) is shown
/// with no button.
pub(crate) fn factory_bar_text(
    bp: Option<&Blueprint>,
    run: &Run,
    held: bool,
) -> Option<(String, FactoryBarAction)> {
    let (text, action) = factory_bar_state(bp, run)?;
    Some(if held {
        (text, action)
    } else {
        (
            format!("{text} (another openOrchestra instance is running it)"),
            FactoryBarAction::None,
        )
    })
}

/// The bar of `run`, which follows `bp` (`None`: its saved workflow could
/// not be read).
fn factory_bar_state(bp: Option<&Blueprint>, run: &Run) -> Option<(String, FactoryBarAction)> {
    Some(match &run.state {
        RunState::Running { stage } => {
            (format!("Factory: {stage} running"), FactoryBarAction::None)
        }
        RunState::Limited { stage, agent, .. } => (
            format!(
                "Factory: {stage} is waiting for {}'s usage limit",
                agent_display(&AgentKind::from(agent.as_str()))
            ),
            FactoryBarAction::None,
        ),
        RunState::AwaitingApproval { stage } => (
            match plan_choice_text(bp, run) {
                Some(choice) => format!("Factory: {stage} is ready for approval: {choice}"),
                None => format!("Factory: {stage} is ready for approval"),
            },
            // An idea's plan is split or built as one on its card, never
            // approved from the bar.
            if has_open_questions(bp, run) || awaits_plan_review(bp, run) {
                FactoryBarAction::Review
            } else {
                FactoryBarAction::Approve
            },
        ),
        RunState::NeedsYou { stage, question } => (
            format!("Factory: {stage} needs you: {}", one_line(question)),
            if run.is_asking() {
                FactoryBarAction::Answer
            } else {
                FactoryBarAction::Retry
            },
        ),
        RunState::Failed { stage, reason } => (
            format!("Factory: {stage} failed: {}", one_line(reason)),
            FactoryBarAction::Retry,
        ),
        // Waiting for a slot under the cap on active runs.
        RunState::Queued { .. } => {
            let text = match run_stage(run) {
                stage if stage.is_empty() => "Factory: queued".to_string(),
                stage => format!("Factory: {stage} queued"),
            };
            (text, FactoryBarAction::None)
        }
        // Task 7 shows ideas and held runs; no bar until then.
        RunState::Completed | RunState::Split { .. } | RunState::Held { .. } => return None,
    })
}

/// The outputs of the latest `Done` attempt that has every one of `keys`.
fn latest_outputs_with<'a>(
    run: &'a Run,
    keys: &[&str],
) -> Option<&'a BTreeMap<String, serde_json::Value>> {
    run.attempts.iter().rev().find_map(|a| match &a.result {
        Some(::factory::StageResult::Done { outputs, .. })
            if keys.iter().all(|k| outputs.contains_key(*k)) =>
        {
            Some(outputs)
        }
        _ => None,
    })
}

/// The "Review notes" section of the PR body: the nits of the latest Done
/// attempt (of any stage) that gave `findings`.
fn review_notes(run: &Run) -> Option<String> {
    let findings = latest_outputs_with(run, &["findings"])?.get("findings")?;
    ::factory::review::nits_section(&::factory::review::parse_findings(findings)?)
}

/// The draft PR a run opens, from the `pr_title` and `pr_body` of the
/// latest Done attempt that gave them (implement's, past any review and CI
/// stages), with the last review's nits; `None` when either is missing or
/// blank (an answer-only or unclear run has nothing to open).
pub(crate) fn pr_request(run: &Run, branch: &str) -> Option<forge::CreatePrRequest> {
    pr_request_with(run, branch, None)
}

/// [`pr_request`], with the `## Proof` and `## Merge risk` sections of a
/// run that verified (`proof`) after the body and review notes, and its
/// proof files attached.
pub(crate) fn pr_request_with(
    run: &Run,
    branch: &str,
    proof: Option<&PrProof>,
) -> Option<forge::CreatePrRequest> {
    let outputs = latest_outputs_with(run, &["pr_title", "pr_body"])?;
    let text = |key: &str| {
        // `"pr_title": null` is a missing title, not one that reads "null".
        let value = outputs.get(key).filter(|v| !v.is_null())?;
        let t = ::factory::value_text(value).trim().to_string();
        (!t.is_empty()).then_some(t)
    };
    let (title, body) = (text("pr_title")?, text("pr_body")?);
    let notes = review_notes(run)
        .map(|n| format!("\n\n{n}"))
        .unwrap_or_default();
    let sections = proof
        .map(|p| format!("\n\n{}", p.sections()))
        .unwrap_or_default();
    Some(forge::CreatePrRequest {
        branch: branch.to_string(),
        title,
        body: format!("{body}{notes}{sections}\n\n---\n{}.", factory_footer(&run.id)),
        base: None,
        draft: true,
        attach: proof.map(PrProof::attachments).unwrap_or_default(),
    })
}

/// The start of the line that ends the body of every PR the factory opens,
/// whatever its run: a PR found open whose body has it was written by the
/// factory, not by the owner (R25, R27).
pub(crate) const FACTORY_FOOTER_MARK: &str = "Opened as a draft by the openOrchestra factory (run ";

/// The line that ends the body of a PR the factory opened for run
/// `run_id` (with a `.` after it).
pub(crate) fn factory_footer(run_id: &str) -> String {
    format!("{FACTORY_FOOTER_MARK}{run_id})")
}

/// The file extensions proof may have: images and videos.
const PROOF_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "mp4", "mov", "webm"];
/// Of those, the videos, which gh gives no alt text.
const VIDEO_EXTENSIONS: [&str; 3] = ["mp4", "mov", "webm"];
/// The most characters of a proof caption, and of the merge-risk report,
/// that go into a PR body (GitHub takes 65 536).
const MAX_CAPTION: usize = 300;
const MAX_RISK_REPORT: usize = 8000;

/// `text` cut to `max` characters, with `…` after the cut.
fn capped(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Why proof was not attached when the GitHub CLI is too old to.
pub(crate) const CANT_ATTACH: &str = "the GitHub CLI here can't attach proof; update gh";

/// What the latest Done attempt of `bp`'s verify stage found; `None` when
/// `bp` has no verify stage or it never finished.
pub(crate) fn run_verify_outcome(run: &Run, bp: &Blueprint) -> Option<::factory::VerifyOutcome> {
    let stage = bp.verify_stage()?;
    run.attempts
        .iter()
        .rev()
        .filter(|a| a.stage == stage)
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => {
                Some(::factory::verify_outcome(outputs))
            }
            _ => None,
        })
}

/// One proof file that can be attached: the path the verify stage listed,
/// its caption, and the file to upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProofItem {
    pub(crate) listed: String,
    pub(crate) caption: String,
    pub(crate) file: forge::Attachment,
}

/// The proof files of `outcome` that can be attached, and each one that
/// can't with why. A file is proof when its path, relative to `cwd`,
/// resolves (links followed) inside `cwd`'s `.harness/proof/`, names a
/// file, and has a proof extension; at most [`forge::MAX_ATTACHMENTS`],
/// each file once.
fn checked_proof(cwd: &Path, outcome: &::factory::VerifyOutcome) -> (Vec<ProofItem>, Vec<(String, String)>) {
    let root = std::fs::canonicalize(cwd).ok();
    let folder = root.as_ref().map(|r| r.join(".harness").join("proof"));
    let mut items: Vec<ProofItem> = Vec::new();
    let mut rejected = Vec::new();
    for proof in &outcome.proof {
        let listed = one_line(proof.path.trim());
        let why = (|| {
            let rel = Path::new(&listed);
            if listed.is_empty() {
                return Err("no path given");
            }
            if rel.is_absolute() || rel.has_root() {
                return Err("not a path in the worktree");
            }
            let ext = rel
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !PROOF_EXTENSIONS.contains(&ext.as_str()) {
                return Err("not an image or video");
            }
            // gh reads `<file>#<alt>`: a `#` in the path would cut it short.
            if listed.contains('#') {
                return Err("the path has a #");
            }
            let (Some(root), Some(folder)) = (&root, &folder) else {
                return Err("the worktree is gone");
            };
            // This guards against an agent's mistakes, not a hostile agent: a
            // hard link or copy into the folder, or a swap after this check,
            // still passes.
            // Joined onto `cwd` as given, not onto the canonical root: a
            // canonical Windows root is a `\\?\` path, which takes neither
            // `/` nor `..`.
            let Ok(resolved) = std::fs::canonicalize(cwd.join(rel)) else {
                return Err("missing");
            };
            if !resolved.starts_with(folder) {
                return Err("outside .harness/proof/");
            }
            if !resolved.is_file() {
                return Err("not a file");
            }
            // Uploaded by its path relative to the worktree, gh's working
            // directory, with no link left in it: `./.harness/proof/…`, with
            // `/` on every system. The body references the same file from
            // its own folder ([`body_ref`]), so gh rewrites the reference
            // to the upload.
            let Ok(tail) = resolved.strip_prefix(root) else {
                return Err("outside .harness/proof/");
            };
            let parts: Vec<String> = tail
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let file = format!("./{}", parts.join("/"));
            if file.contains('#') {
                return Err("the path has a #");
            }
            if file.contains(|c: char| c.is_whitespace() || "()[]<>".contains(c)) {
                return Err("the path has a character a Markdown link can't hold");
            }
            let file = PathBuf::from(file);
            if items.iter().any(|i| i.file.path == file) {
                return Err("listed twice");
            }
            if items.len() >= forge::MAX_ATTACHMENTS {
                return Err("more than 50 proof files");
            }
            let caption = capped(one_line(proof.caption.trim()).trim(), MAX_CAPTION);
            let caption = if caption.is_empty() { listed.clone() } else { caption };
            let alt = if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
                String::new()
            } else {
                caption.clone()
            };
            Ok(ProofItem {
                listed: listed.clone(),
                caption,
                file: forge::Attachment { path: file, alt },
            })
        })();
        match why {
            Ok(item) => items.push(item),
            Err(why) => rejected.push((listed, why.to_string())),
        }
    }
    (items, rejected)
}

/// The proof files of `outcome` (paths relative to `cwd`) that can be
/// attached, and a `<path>: <why>` line for each one that can't
/// ([`checked_proof`]).
#[cfg(test)]
pub(crate) fn proof_files(cwd: &Path, outcome: &::factory::VerifyOutcome) -> (Vec<forge::Attachment>, Vec<String>) {
    let (items, rejected) = checked_proof(cwd, outcome);
    (
        items.into_iter().map(|i| i.file).collect(),
        rejected.into_iter().map(|(path, why)| format!("{path}: {why}")).collect(),
    )
}

/// Where the PR body is written for gh to read (`--body-file`), relative to
/// the worktree: under `.harness/`, so it is never the agent's change, and
/// off gh's command line, which has a length limit on Windows (R26).
pub(crate) const PR_BODY_FILE: &str = ".harness/pr-body.md";

/// How the PR body references a proof file attached by `file`
/// (`./.harness/proof/…`, relative to the worktree, gh's working
/// directory): relative to the body file's folder, `.harness/`, the way gh
/// reads a body file's paths, so `./proof/…`. Both name the same file, so
/// gh rewrites the reference to the upload (R13).
pub(crate) fn body_ref(file: &Path) -> String {
    let file = file.to_string_lossy();
    match file.strip_prefix("./.harness/") {
        Some(rest) => format!("./{rest}"),
        None => file.into_owned(),
    }
}

/// An attached proof file's lines in the Proof section: its caption, and
/// under it the image reference gh rewrites to the upload.
fn proof_line(item: &ProofItem) -> String {
    let alt = item
        .caption
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    format!("- {}\n  ![{alt}]({})", item.caption, body_ref(&item.file.path))
}

/// What a run that verified puts in its PR: the verify outcome, the proof
/// files to attach, and those it can't, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrProof {
    pub(crate) outcome: ::factory::VerifyOutcome,
    pub(crate) items: Vec<ProofItem>,
    pub(crate) rejected: Vec<(String, String)>,
}

impl PrProof {
    /// `run`'s proof, its files checked in its worktree `cwd`; `None` when
    /// it has no verify outcome ([`run_verify_outcome`]).
    pub(crate) fn of(run: &Run, bp: &Blueprint, cwd: &Path) -> Option<Self> {
        let outcome = run_verify_outcome(run, bp)?;
        let (items, rejected) = checked_proof(cwd, &outcome);
        Some(PrProof { outcome, items, rejected })
    }

    /// The same proof when nothing can be attached: every file is not
    /// attached, `why`.
    pub(crate) fn unattached(&self, why: &str) -> Self {
        let mut rejected: Vec<(String, String)> = self
            .items
            .iter()
            .map(|i| (i.listed.clone(), why.to_string()))
            .collect();
        rejected.extend(self.rejected.iter().cloned());
        PrProof {
            outcome: self.outcome.clone(),
            items: Vec::new(),
            rejected,
        }
    }

    /// The files to upload.
    pub(crate) fn attachments(&self) -> Vec<forge::Attachment> {
        self.items.iter().map(|i| i.file.clone()).collect()
    }

    /// The `## Proof` section and the `## Merge risk` section (the risk
    /// report). The Proof section leads, for an app verify found broken,
    /// with `Verify found the change broken:` and each problem (with its fix
    /// when one was given); then `No UI change: <reason>` for a change with
    /// no UI, `Verify could not run the app: <reason>` for a UI change whose
    /// app would not start, or `No proof of the UI change.` for one with
    /// nothing to attach; then each attached file's caption with an inline
    /// reference to it ([`body_ref`]), and a `Not attached: <path>: <why>`
    /// line for each file left out.
    pub(crate) fn sections(&self) -> String {
        let mut lines = Vec::new();
        let outcome = &self.outcome;
        let line = |text: &str| capped(one_line(text.trim()).trim(), MAX_CAPTION);
        if outcome.works == ::factory::Works::Broken {
            if outcome.problems.is_empty() {
                lines.push("Verify found the change broken.".to_string());
            } else {
                lines.push("Verify found the change broken:".to_string());
            }
            for (problem, fix) in &outcome.problems {
                match fix.as_deref().map(line).filter(|f| !f.is_empty()) {
                    Some(fix) => lines.push(format!("- {} (fix: {fix})", line(problem))),
                    None => lines.push(format!("- {}", line(problem))),
                }
            }
        }
        let reason = one_line(outcome.ui_reason.trim());
        if !outcome.ui_change {
            lines.push(format!("No UI change: {reason}"));
        } else if outcome.works == ::factory::Works::CouldNotRun {
            lines.push(match reason.trim() {
                "" => "Verify could not run the app.".to_string(),
                reason => format!("Verify could not run the app: {reason}"),
            });
        } else if self.items.is_empty() {
            lines.push("No proof of the UI change.".to_string());
        }
        // Each file under its caption: gh replaces the reference to the
        // file it is given to attach with the upload.
        for item in &self.items {
            lines.push(proof_line(item));
        }
        for (path, why) in &self.rejected {
            lines.push(format!("- Not attached: {path}: {why}"));
        }
        let section = |heading: &str, text: &str| match text.trim() {
            "" => heading.to_string(),
            text => format!("{heading}\n\n{text}"),
        };
        format!(
            "{}\n\n{}",
            section("## Proof", &lines.join("\n")),
            section("## Merge risk", &capped(&self.outcome.risk_report, MAX_RISK_REPORT))
        )
    }

    /// The listed paths not attached when gh reports `failed` of the files
    /// it was sent: those left out first, then the failed uploads.
    fn not_attached(&self, failed: &[PathBuf]) -> Vec<String> {
        let mut paths: Vec<String> = self.rejected.iter().map(|(p, _)| p.clone()).collect();
        paths.extend(
            self.items
                .iter()
                .filter(|i| failed.contains(&i.file.path))
                .map(|i| i.listed.clone()),
        );
        paths
    }
}

/// The branch `run` works on: an item's `<task branch>-<k>`, else the
/// task's own branch.
pub(crate) fn run_branch(run: &Run, task_branch: &str) -> String {
    match run.item {
        Some(k) => ::factory::item_branch(task_branch, k),
        None => task_branch.to_string(),
    }
}

/// The branch item `k` is cut from: the task branch (which holds the
/// idea's spec and plan) for item 1, else the branch of item `k - 1`.
pub(crate) fn item_source(task_branch: &str, k: u32) -> String {
    match k {
        0 | 1 => task_branch.to_string(),
        k => ::factory::item_branch(task_branch, k - 1),
    }
}

/// The base of item `k`'s PR: the repository's default branch (`None`) for
/// item 1, else the branch of item `k - 1`.
pub(crate) fn item_pr_base(task_branch: &str, k: u32) -> Option<String> {
    (k > 1).then(|| ::factory::item_branch(task_branch, k - 1))
}

/// What a run with item number `item` catches up with, and an item's
/// `base` input: the item below's branch for item 2 and up, else
/// `default_ref` (`<remote>/<default branch>`).
pub(crate) fn base_ref(item: Option<u32>, task_branch: &str, default_ref: &str) -> String {
    match item {
        Some(k) if k > 1 => ::factory::item_branch(task_branch, k - 1),
        _ => default_ref.to_string(),
    }
}

/// What `sync_base` replays an item's own commits from (its `cut`): for
/// item 2 and up, the run's cut point `cut_from` and the branch below,
/// `onto`. Item 1 (and a run that is not an item) replays everything its
/// base lacks, the idea's spec and plan included (R30): `None`, as for a
/// run with no cut point.
pub(crate) fn sync_cut<'a>(item: Option<u32>, cut_from: Option<&'a str>, onto: &'a str) -> Option<(&'a str, &'a str)> {
    cut_from.filter(|_| item.is_some_and(|k| k > 1)).map(|c| (c, onto))
}

/// Where a task's run reports: the Linear ticket or GitHub issue it came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TicketTarget {
    Linear(worktrees::LinearTicketRef),
    GitHub(worktrees::GithubIssueRef),
}

/// Where an item's PR sits in its stack, for its body: part `k` of `n` of
/// the idea named `idea`, over the PR `below` (none for item 1), built to
/// the plan document at `plan_path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemPart {
    pub(crate) k: u32,
    pub(crate) n: u32,
    pub(crate) idea: String,
    pub(crate) below: Option<String>,
    pub(crate) plan_path: Option<String>,
}

/// The GitHub issue a PR closes: a stack item's PR is one part of the work,
/// so only the PR of a run that is not an item closes the issue. Nor does
/// a task that also has a Linear ticket (`linear`): Linear wins, as for its
/// comments, so the issue isn't closed by work it isn't told about.
pub(crate) fn closes_for<'a>(
    part: Option<&ItemPart>,
    linear: bool,
    issue: Option<&'a worktrees::GithubIssueRef>,
) -> Option<&'a worktrees::GithubIssueRef> {
    issue.filter(|_| part.is_none() && !linear)
}

/// `req` with a `Closes owner/name#N` line, so merging it closes the issue:
/// before the factory footer's separator, or at the end without one.
pub(crate) fn with_closes(mut req: forge::CreatePrRequest, issue: &worktrees::GithubIssueRef) -> forge::CreatePrRequest {
    let line = format!("\n\nCloses {}#{}", issue.repo, issue.number);
    match req.body.rfind("\n\n---\n") {
        Some(at) => req.body.insert_str(at, &line),
        None => req.body.push_str(&line),
    }
    req
}

/// How many items idea `idea`'s plan was split into, for its items' PR
/// bodies: its `Split { items }`, else (the idea not loaded here, or no
/// longer split) the `loaded` item runs.
pub(crate) fn chain_size(idea: Option<&Run>, loaded: usize) -> u32 {
    match idea.map(|r| &r.state) {
        Some(RunState::Split { items }) => *items,
        _ => loaded as u32,
    }
}

/// The idea's name in its items' PRs: the task's name, else the first line
/// of the idea's request.
pub(crate) fn idea_name(task_name: &str, idea_request: Option<&str>) -> String {
    let name = task_name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    idea_request
        .and_then(|r| r.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or_default()
        .to_string()
}

/// `req` as the PR of a stacked item: based on the branch below it
/// (`base`, `None` for item 1), its body opening with
/// `Part <k> of <N> of ‘<idea>’`, a link to the PR below and the plan.
pub(crate) fn stack_pr(
    mut req: forge::CreatePrRequest,
    part: &ItemPart,
    base: Option<String>,
) -> forge::CreatePrRequest {
    let mut head = vec![format!(
        "Part {} of {} of \u{2018}{}\u{2019}",
        part.k, part.n, part.idea
    )];
    let mut links = Vec::new();
    if let Some(below) = &part.below {
        links.push(format!("Based on the PR below: {below}"));
    }
    if let Some(plan) = &part.plan_path {
        links.push(format!("The plan: `{plan}`"));
    }
    if !links.is_empty() {
        head.push(links.join("\n"));
    }
    head.push(req.body);
    req.body = head.join("\n\n");
    req.base = base;
    req
}

/// The PR `run` opened or left: the `pr_url` of its latest Done attempt
/// (of any stage) that recorded one.
fn run_pr_url(run: &Run) -> Option<String> {
    run.attempts.iter().rev().find_map(|a| match &a.result {
        Some(::factory::StageResult::Done { outputs, .. }) => outputs
            .get("pr_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(String::from),
        _ => None,
    })
}

/// The plan document an idea's plan stage committed: its latest Done
/// `plan_path`.
fn plan_path(idea: &Run) -> Option<String> {
    let path = ::factory::value_text(latest_outputs_with(idea, &["plan_path"])?.get("plan_path")?);
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// The note Retry passes to an idea whose plan could not be split (no
/// items, more than 12, unreadable ones): the reason, so the planner sees
/// what to correct. `None` for any other run or failure.
pub(crate) fn split_retry_note(run: &Run, bp: &Blueprint) -> Option<String> {
    let RunState::Failed { stage, reason } = &run.state else {
        return None;
    };
    let split_stage = bp.stage(stage).is_some_and(|s| s.split.is_some());
    // A failed split leaves the approved attempt Done; a stop does not count.
    let done = matches!(
        run.current().and_then(|a| a.result.as_ref()),
        Some(::factory::StageResult::Done { .. })
    );
    if run.parent.is_some() || !split_stage || reason == ::factory::STOPPED_REASON {
        return None;
    }
    // A plan sent back before approval and still wrong: its problem.
    const STILL_INVALID: &str = "the agent's result was still invalid after a correction: ";
    match reason.strip_prefix(STILL_INVALID) {
        Some(problem) => Some(problem.to_string()),
        None => done.then(|| reason.clone()),
    }
}

/// The run of a chain a run belongs to: an item's idea, else itself.
pub(crate) fn chain_root(run: &Run) -> &str {
    run.parent.as_deref().unwrap_or(&run.id)
}

/// The note an action on a run gets when the run can't be loaded because
/// another run of its task, outside its chain, is active.
pub(crate) const ANOTHER_RUN_ACTIVE_NOTE: &str = "another run of this task is active; try again once it stops";

/// Whether a run of task `task_id` among `runs`, outside the chain whose
/// root is `root` ([`chain_root`]), is active: a run of that chain is not
/// loaded meanwhile.
pub(crate) fn other_chain_active<'a>(runs: impl IntoIterator<Item = &'a Run>, task_id: &str, root: &str) -> bool {
    runs.into_iter()
        .any(|r| r.task_id == task_id && r.is_active() && chain_root(r) != root)
}

/// Whether idea `idea` was really split into items: it is `Split`, or it
/// was stopped on its approved plan (a stopped idea keeps its items). An
/// idea still waiting on its plan's approval, say, has none: items found
/// for it are left over from a split whose save did not finish, and are
/// neither loaded nor started.
pub(crate) fn idea_was_split(idea: &Run) -> bool {
    matches!(idea.state, RunState::Split { .. })
        || (idea.is_stopped()
            && matches!(
                idea.current().and_then(|a| a.result.as_ref()),
                Some(::factory::StageResult::Done { .. })
            ))
}

/// Whether `run`, among its task's `runs`, belongs: any run that is not an
/// item, and an item whose idea is there and [`idea_was_split`].
pub(crate) fn chain_member_kept(run: &Run, runs: &[Run]) -> bool {
    let Some(parent) = &run.parent else {
        return true;
    };
    runs.iter()
        .find(|r| &r.id == parent)
        .is_some_and(idea_was_split)
}

/// Repair, on load, a chain whose last transition was only half saved:
/// a completed item whose next is still held on it releases that one
/// ([`::factory::chain_advance`]), and an idea every item of which
/// completed is `Completed`. `items` may hold other ideas'. Whether
/// anything changed.
pub(crate) fn repair_chain(idea: &mut Run, items: &mut [Run], now: &str) -> bool {
    if !matches!(idea.state, RunState::Split { .. }) {
        return false;
    }
    let mut changed = false;
    let done: Vec<u32> = items
        .iter()
        .filter(|r| r.parent.as_deref() == Some(idea.id.as_str()))
        .filter(|r| r.state == RunState::Completed)
        .filter_map(|r| r.item)
        .collect();
    for k in done {
        if ::factory::chain_advance(items, &idea.id, k, now).is_some() {
            changed = true;
        }
    }
    let refs: Vec<&Run> = items.iter().collect();
    if chain_built(idea, &refs) {
        idea.state = RunState::Completed;
        changed = true;
    }
    changed
}

/// Repair, on load, a stopped idea whose Stop was only half saved: its
/// items still queued, held or at work are stopped as
/// [`Run::stop_idea`] would have ([`Run::stop_chain_items`]). Whether any
/// changed.
pub(crate) fn repair_stopped_chain(idea: &Run, items: &mut [Run], bp: &Blueprint, now: &str) -> bool {
    idea.parent.is_none() && idea.is_stopped() && idea.stop_chain_items(items, bp, now)
}

/// Remove the files of runs `ids` from `runs_dir`: the items a split wrote
/// before its save failed, so none is left to start without its idea.
pub(crate) fn remove_chain_items(runs_dir: &Path, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    // Through the open runs folder: a link there, or at a run, is removed
    // or refused, never followed.
    let dir = match ::factory::existing_runs_dir(runs_dir) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            log::warn!("could not open factory runs {}: {e}", runs_dir.display());
            return;
        }
    };
    for id in ids {
        if let Err(e) = dir.remove_tree(id) {
            log::warn!("could not remove factory run {id}: {e}");
        }
    }
}

/// The item runs of idea `idea` on disk in `runs_dir`, by their folders
/// (`<idea>-item-<k>`, [`item_run_id`]), whatever their `run.json` says.
pub(crate) fn idea_item_ids_on_disk(runs_dir: &Path, idea: &str) -> Vec<String> {
    let prefix = format!("{idea}-item-");
    let Ok(dir) = ::factory::existing_runs_dir(runs_dir) else {
        return Vec::new();
    };
    let Ok(names) = dir.names() else {
        return Vec::new();
    };
    let mut ids: Vec<String> = names
        .into_iter()
        .filter_map(|n| n.into_string().ok())
        .filter(|name| {
            name.strip_prefix(&prefix)
                .is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
        })
        // Only a plain folder, never one reached through a link.
        .filter(|name| dir.existing_subdir(name).is_ok())
        .collect();
    ids.sort();
    ids
}

/// Remove every item run of idea `idea` from `runs_dir`
/// ([`idea_item_ids_on_disk`]): ones a split wrote before a crash cut its
/// save short, a larger plan's, or those of an idea stopped before its
/// plan was approved. An unapproved plan never builds (R13).
pub(crate) fn remove_idea_items(runs_dir: &Path, idea: &str) {
    remove_chain_items(runs_dir, &idea_item_ids_on_disk(runs_dir, idea));
}

/// Write idea `idea`'s new `items` to `runs_dir`, each leased here, with a
/// copy of the idea's workflow `bp` ([`save_chain_items`]). Any item runs
/// of the idea already there go first ([`remove_idea_items`]), so a re-split
/// leaves none of an earlier one. `Err` is why it could not, with nothing
/// of the split left behind: the items it leased (and may have written)
/// are removed.
pub(crate) fn write_split_items(
    runs_dir: &Path,
    idea: &str,
    bp: &Blueprint,
    items: &[Run],
) -> Result<Vec<std::fs::File>, String> {
    // Before the leases: each item's lock lives in its run folder.
    remove_idea_items(runs_dir, idea);
    let mut leases = Vec::new();
    let mut problem = None;
    for item in items {
        match lease_run(runs_dir, &item.id) {
            Ok(Some(lease)) => leases.push(lease),
            Ok(None) => {
                problem = Some(format!("another openOrchestra instance holds {}", item.id));
                break;
            }
            Err(e) => {
                problem = Some(e.to_string());
                break;
            }
        }
    }
    if problem.is_none()
        && let Err(e) = save_chain_items(runs_dir, bp, items)
    {
        problem = Some(e.to_string());
    }
    match problem {
        None => Ok(leases),
        Some(e) => {
            let written: Vec<String> = items.iter().take(leases.len()).map(|r| r.id.clone()).collect();
            drop(leases);
            remove_chain_items(runs_dir, &written);
            Err(e)
        }
    }
}

/// Stop `run` (of workflow `bp`, its runs in `runs_dir`) as
/// [`Run::stop`] does. An idea stopped on its split stage's approval is
/// never split, so the items of it on disk go first
/// ([`remove_idea_items`]), before the stop can be saved.
pub(crate) fn stop_run(run: &mut Run, bp: &Blueprint, runs_dir: &Path, now: &str) -> Step {
    if awaits_split_approval(run, bp) {
        remove_idea_items(runs_dir, &run.id);
    }
    run.stop(bp, now)
}

/// Mark `run` (of workflow `bp`, its runs in `runs_dir`) done as
/// [`Run::mark_done`] does. An idea marked done on its split stage's
/// approval is never split, so the items of it on disk go first, as on
/// [`stop_run`].
pub(crate) fn mark_done_run(run: &mut Run, bp: &Blueprint, runs_dir: &Path, now: &str) -> Step {
    if awaits_split_approval(run, bp) {
        remove_idea_items(runs_dir, &run.id);
    }
    run.mark_done(bp, now)
}

/// What [`mark_done_on_disk`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiskMarkDone {
    /// The run was marked done and saved.
    Marked,
    /// Another openOrchestra instance holds the run's lease: nothing
    /// changed.
    Elsewhere,
    /// The run is not on disk, or no longer failed: nothing changed.
    Unchanged,
}

/// Mark failed run `run_id` (of workflow `bp`, its runs in `runs_dir`) done
/// on disk, as history: under its lease, which is let go when done, read,
/// marked ([`mark_done_run`]) and saved. Never loaded into the app, and
/// nothing in a worktree is touched (an archived task's is gone).
pub(crate) fn mark_done_on_disk(
    runs_dir: &Path,
    run_id: &str,
    bp: &Blueprint,
    now: &str,
) -> std::io::Result<DiskMarkDone> {
    // Not one to create a run folder for.
    if !runs_dir.join(run_id).join("run.json").is_file() {
        return Ok(DiskMarkDone::Unchanged);
    }
    let Some(_lease) = lease_run(runs_dir, run_id)? else {
        return Ok(DiskMarkDone::Elsewhere);
    };
    let Some(mut run) = ::factory::load_runs(runs_dir).into_iter().find(|r| r.id == run_id) else {
        return Ok(DiskMarkDone::Unchanged);
    };
    if !matches!(run.state, RunState::Failed { .. }) || mark_done_run(&mut run, bp, runs_dir, now) != Step::Finish {
        return Ok(DiskMarkDone::Unchanged);
    }
    ::factory::save_run(runs_dir, &run)?;
    Ok(DiskMarkDone::Marked)
}

/// Whether item run `run` may be marked done, its idea's items in `items`
/// (which may hold other ideas'): only in its turn (every item before it
/// completed, [`first_open_item`]), so the chain never moves past one
/// still building; and, unless it is the last item, once its branch was
/// cut (`cut_from`, or an attempt that opened its agent's tab), as the next
/// item is cut from that branch ([`item_source`]). Any run that is not an
/// item may be.
pub(crate) fn chain_allows_mark_done(run: &Run, items: &[Run]) -> bool {
    let (Some(idea), Some(k)) = (run.parent.as_deref(), run.item) else {
        return true;
    };
    let cut = run.cut_from.is_some() || run.attempts.iter().any(|a| a.tab_id.is_some());
    let later = items
        .iter()
        .any(|r| r.parent.as_deref() == Some(idea) && r.item.is_some_and(|j| j > k));
    first_open_item(items, idea) == Some(k) && (cut || !later)
}

/// Why Mark as done refuses an item ([`chain_allows_mark_done`]).
pub(crate) const ITEM_MARK_DONE_NOTE: &str =
    "an item can be marked done only once it has started and the items before it are done; stop the plan instead";

/// Whether stopped idea `idea` is left with nothing to build once its
/// items in `items` (which may hold other ideas') are all completed, the
/// last of them marked done by hand: it is then marked done too, as no
/// Retry could resume it ([`Run::retry_idea`] parks) and Mark as done is
/// not offered on an idea with items.
pub(crate) fn stopped_chain_done(idea: &Run, items: &[Run]) -> bool {
    let mut own = items.iter().filter(|r| r.parent.as_deref() == Some(idea.id.as_str())).peekable();
    idea.parent.is_none()
        && idea.is_stopped()
        && own.peek().is_some()
        && own.all(|r| r.state == RunState::Completed)
}

/// Whether `run` is an idea waiting for its split stage's approval: a Stop
/// now leaves it with no items, so any on disk must go
/// ([`remove_idea_items`]); a stopped idea's items are otherwise kept and
/// built on Retry.
pub(crate) fn awaits_split_approval(run: &Run, bp: &Blueprint) -> bool {
    let RunState::AwaitingApproval { stage } = &run.state else {
        return false;
    };
    run.parent.is_none() && bp.stage(stage).is_some_and(|s| s.split.is_some())
}

/// Whether task `task_id`'s chain is building among `runs`: an idea of it
/// was split ([`idea_was_split`]: split now, or stopped with its items) and
/// not every item is built. Meanwhile the factory alone pushes the task's
/// branches: a stopped chain may have left the worktree on an item's
/// branch, and Retry builds on. A stopped idea counts only with an item
/// that did not complete (one stopped on its plan's approval has none).
pub(crate) fn chain_building(runs: &[&Run], task_id: &str) -> bool {
    runs.iter().any(|idea| {
        let items = || runs.iter().filter(|r| r.parent.as_deref() == Some(idea.id.as_str()));
        let open = || items().any(|r| r.state != RunState::Completed);
        idea.task_id == task_id
            && idea.parent.is_none()
            && match idea.state {
                RunState::Split { .. } => !chain_built(idea, runs),
                _ => idea_was_split(idea) && open(),
            }
    })
}

/// The note the Push button gives on a task whose chain is building.
pub(crate) const CHAIN_PUSH_NOTE: &str =
    "the factory pushes this task's branches while it builds its stack";

/// The run a task's bar, chips and row actions follow, given its `newest`
/// run among `runs` (the task's): for a split idea, its first item that
/// has not completed (the one running, queued, waiting on you, failed or
/// stopped), else the idea itself once every item completed. Any other
/// run is followed itself.
pub(crate) fn chain_current<'a>(runs: &[&'a Run], newest: &'a Run) -> &'a Run {
    let root = chain_root(newest);
    let items = || runs.iter().copied().filter(|r| r.parent.as_deref() == Some(root));
    if items().next().is_none() {
        return newest;
    }
    // Items left over from an unfinished split: the idea is what waits.
    if let Some(idea) = runs.iter().copied().find(|r| r.id == root)
        && !idea_was_split(idea)
    {
        return idea;
    }
    items()
        .filter(|r| r.state != RunState::Completed)
        .min_by_key(|r| r.item)
        .or_else(|| runs.iter().copied().find(|r| r.id == root))
        .unwrap_or(newest)
}

/// The first item of idea `idea` among `items` that has not completed: the
/// one Retry on a stopped idea resumes.
pub(crate) fn first_open_item(items: &[Run], idea: &str) -> Option<u32> {
    items
        .iter()
        .filter(|r| r.parent.as_deref() == Some(idea) && r.state != RunState::Completed)
        .filter_map(|r| r.item)
        .min()
}

/// Whether idea `idea` is built: it is split into `items` runs and every
/// one of them among `runs` completed.
pub(crate) fn chain_built(idea: &Run, runs: &[&Run]) -> bool {
    let RunState::Split { items } = idea.state else {
        return false;
    };
    let completed = runs
        .iter()
        .filter(|r| r.parent.as_deref() == Some(idea.id.as_str()))
        .filter(|r| r.state == RunState::Completed)
        .count();
    items > 0 && completed == items as usize
}

/// The id of item `k` of idea `idea`. Not `<idea>-<k>`: a run started in
/// the same second as another is already named so.
pub(crate) fn item_run_id(idea: &str, k: u32) -> String {
    format!("{idea}-item-{k:02}")
}

/// The note an item that would start on a worktree with uncommitted
/// changes fails with.
pub(crate) const DIRTY_TREE_NOTE: &str =
    "the worktree has uncommitted changes; commit or discard them and Retry";

/// A git error as a run's failure note: git's own message when it gave one
/// (a refused `branch_from` puts its note there), else the error.
fn git_note(e: &worktrees::GitError) -> String {
    match e {
        worktrees::GitError::Failed { stderr, .. } if !stderr.trim().is_empty() => {
            stderr.trim().to_string()
        }
        other => other.to_string(),
    }
}

/// Put the worktree at `dir` on item branch `branch` before the item's
/// stage starts, and say where the item's own commits start: its cut
/// point (R29), the head of `from` it sits on. Already on it: nothing to
/// do (its own work in progress stays), and the cut point is `from`'s
/// head while the branch holds it, else unknown (`None`, the run keeps
/// its own). Otherwise the tree must be clean ([`DIRTY_TREE_NOTE`]), and
/// the branch is cut from `from` (the branch below), or switched to when
/// it already exists on top of `from`: either way `from`'s head is where
/// it left it. `Err` is the note the item fails with; the worktree is
/// left as it was.
pub(crate) fn prepare_item_branch<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    from: &str,
) -> Result<Option<String>, String> {
    // The factory's own stage files are never the agent's changes.
    if let Err(e) = git.exclude_locally(dir, &[".harness/"]) {
        log::warn!("could not exclude .harness/ in {}: {e}", dir.display());
    }
    let from_head = git.commit_of(dir, &format!("refs/heads/{from}"));
    let current = git.current_branch(dir).map_err(|e| git_note(&e))?;
    if current == branch {
        return Ok(from_head.filter(|h| git.is_ancestor(dir, h, "HEAD").unwrap_or(false)));
    }
    if !git.is_clean(dir).map_err(|e| git_note(&e))? {
        return Err(DIRTY_TREE_NOTE.to_string());
    }
    if !git.ref_exists(dir, &format!("refs/heads/{from}")) {
        return Err(format!(
            "the branch \u{2018}{from}\u{2019} is gone, so \u{2018}{branch}\u{2019} cannot be cut from it"
        ));
    }
    git.branch_from(dir, branch, from).map_err(|e| git_note(&e))?;
    Ok(from_head)
}

/// The note a `sync_base` that hit conflicts fails with.
pub(crate) fn sync_conflict_note(base: &str, files: &[String]) -> String {
    format!(
        "the branch conflicts with {base}: {}; resolve it and Retry",
        files.join(", ")
    )
}

/// The note a `sync_base` fails with when it finds a rebase already in
/// progress in the worktree (one a conflict stage left stopped), which it
/// aborted.
pub(crate) const MID_REBASE_NOTE: &str =
    "the branch was left in the middle of a rebase, so the rebase was aborted; Retry";

/// What a `sync_base` job did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Synced {
    /// The branch already had its base.
    UpToDate,
    /// The branch was replayed onto its base.
    Rebased,
    /// The branch is already on the remote (named), so it was left alone:
    /// rebasing it would rewrite published commits that a plain push could
    /// never replace.
    Published(String),
    /// The replay stopped on conflicts in these files and was left so, the
    /// rebase in progress, for the workflow's conflict stage to resolve.
    Conflict { files: Vec<String> },
}

impl Synced {
    /// The outcome the job ends its stage with, the route it picks: the
    /// conflict route for a conflict left stopped, else the plain one.
    pub(crate) fn outcome(&self) -> Option<&'static str> {
        matches!(self, Synced::Conflict { .. }).then_some(::factory::CONFLICT)
    }

    /// The job's outputs, with `onto` as its `base`. A conflict left
    /// stopped names its files and the git state instead.
    pub(crate) fn outputs(&self, onto: &str) -> BTreeMap<String, serde_json::Value> {
        if let Synced::Conflict { files } = self {
            return BTreeMap::from([
                ("base".to_string(), serde_json::json!(onto)),
                ("files".to_string(), serde_json::json!(files)),
                ("rebase_in_progress".to_string(), serde_json::json!(true)),
            ]);
        }
        let mut outputs = BTreeMap::from([
            ("base".to_string(), serde_json::json!(onto)),
            (
                "rebased".to_string(),
                serde_json::json!(*self == Synced::Rebased),
            ),
        ]);
        if let Synced::Published(remote) = self {
            outputs.insert(
                "note".to_string(),
                serde_json::json!(format!("the branch is already on {remote}; not rebased")),
            );
        }
        outputs
    }
}

/// A `sync_base` job: fetch `remote` through `net` (killed at its
/// deadline, so the job always returns and Restack is never held for
/// good), then rebase the worktree's branch onto `onto` with `git`, and
/// say what it did with the commit of `onto` it now sits on (resolved once,
/// after the fetch; `None` when it was left alone). `published`: the
/// branch left alone when `<remote>/<branch>` exists after the fetch
/// ([`Synced::Published`]): a task branch, or an item's once its run
/// opened a PR ([`sync_published`]); an item's branch before then (`None`)
/// is always rebased. `cut`: for an item above item 1, its run's cut point and
/// the branch below; only the item's own commits are replayed then (R31,
/// [`own_commits_from`]), else (no cut point, or not in the branch's
/// history; item 1) everything `onto` lacks. A conflict is `Err` with
/// [`sync_conflict_note`], the rebase aborted and the worktree clean;
/// with `keep_conflict` (the run's workflow has a conflict route on the
/// stage, [`Blueprint::conflict_route`]) it is left stopped instead, the
/// rebase in progress, and is [`Synced::Conflict`] with no new commit to
/// sit on. A rebase already in progress when it starts (one a conflict
/// stage left) is aborted, and the job fails with [`MID_REBASE_NOTE`]:
/// mid-rebase, HEAD already sits on the base, which would pass for up to
/// date.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_base<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    net: &DeadlineRunner,
    dir: &Path,
    remote: &str,
    onto: &str,
    published: Option<&str>,
    cut: Option<(&str, &str)>,
    keep_conflict: bool,
) -> Result<(Synced, Option<String>), String> {
    if abort_left_rebase(git, dir)? {
        return Err(MID_REBASE_NOTE.to_string());
    }
    // A kill before this one is not the fetch's.
    let _ = net.timed_out();
    if let Err(e) = GitWorktrees::new(net.clone()).fetch(dir, remote) {
        return Err(net.timed_out_note("the fetch").unwrap_or_else(|| git_note(&e)));
    }
    if published.is_some_and(|b| git.ref_exists(dir, &format!("refs/remotes/{remote}/{b}"))) {
        return Ok((Synced::Published(remote.to_string()), None));
    }
    let at = git
        .commit_of(dir, onto)
        .ok_or_else(|| format!("could not find {onto}"))?;
    let branch = git.current_branch(dir).map_err(|e| git_note(&e))?;
    let from = cut.and_then(|(cut_from, below)| own_commits_from(git, dir, &branch, Some(cut_from), Some(below)));
    let outcome = match (&from, keep_conflict) {
        (from, true) => git.rebase_onto_keep_conflict(dir, &at, from.as_deref()),
        (Some(from), false) => git.rebase_onto_from(dir, &at, from),
        (None, false) => git.rebase_onto(dir, &at),
    };
    let synced = match outcome.map_err(|e| git_note(&e))? {
        worktrees::RebaseOutcome::UpToDate => Synced::UpToDate,
        worktrees::RebaseOutcome::Rebased => Synced::Rebased,
        worktrees::RebaseOutcome::Conflict { files } if keep_conflict => {
            return Ok((Synced::Conflict { files }, None));
        }
        worktrees::RebaseOutcome::Conflict { files } => return Err(sync_conflict_note(onto, &files)),
    };
    Ok((synced, Some(at)))
}

/// The branch a `sync_base` job of `run` (whose task's branch is
/// `task_branch`) leaves alone once it is on the remote: a task branch, and
/// an item's own branch once its run recorded an open PR (a verify again,
/// or a held run's Retry, goes through sync_base after the PR is open:
/// rewriting the branch would have its plain push refused). `None`, an
/// item's branch before its PR, always catches up.
pub(crate) fn sync_published(run: &Run, bp: &Blueprint, task_branch: &str) -> Option<String> {
    match run.item {
        None => Some(task_branch.to_string()),
        Some(_) => open_pr_url(run, bp).map(|_| run_branch(run, task_branch)),
    }
}

/// Abort a rebase left in progress in the worktree at `dir`
/// ([`GitWorktrees::abort_rebase`]), so it is clean again; whether there
/// was one.
pub(crate) fn abort_left_rebase<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
) -> Result<bool, String> {
    git.abort_rebase(dir).map_err(|e| git_note(&e))
}

/// [`prepare_item_branch`], unless the worktree is in the middle of a
/// rebase of the item's own branch `branch` (a conflict its catch-up stage
/// left stopped for the conflict stage): then nothing runs that would
/// refuse or disturb it, and the cut point is unknown (`None`, the run
/// keeps its own).
pub(crate) fn prepare_item_unless_rebasing<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    from: &str,
) -> Result<Option<String>, String> {
    let rebasing = git.rebase_head_name(dir).map_err(|e| git_note(&e))?;
    if rebasing.as_deref() == Some(format!("refs/heads/{branch}").as_str()) {
        return Ok(None);
    }
    prepare_item_branch(git, dir, branch, from)
}

/// Whether a `sync_base` job of `run` that ended with `outcome` left a
/// rebase no stage will resolve: it kept a conflict, but its attempt no
/// longer runs (`on_attempts`: the run still has the attempts it had when
/// the job started). A Stop adds no attempt but ends the run; a Stop and
/// Retry adds one, whose own sync_base waits for the abort
/// ([`sync_waits_on_jobs`]).
/// Whether a deliver stage's read, begun when `run` had `attempts`
/// attempts, goes on to push, open or mark a PR: the same attempt still
/// runs. Stop and Mark as done add no attempt but end the run, and then
/// nothing more is pushed.
pub(crate) fn deliver_goes_on(run: &Run, attempts: usize) -> bool {
    run.attempts.len() == attempts && matches!(run.state, RunState::Running { .. })
}

pub(crate) fn kept_conflict_orphaned(run: &Run, outcome: Option<&str>, on_attempts: bool) -> bool {
    outcome == Some(::factory::CONFLICT) && !(on_attempts && matches!(run.state, RunState::Running { .. }))
}

/// Whether `run`, failed (or stopped), may have left a rebase stopped in
/// its worktree, for the app to abort: it failed at a catch-up stage that
/// keeps its conflicts ([`Blueprint::conflict_route`]), or at the stage it
/// hands them to. A run marked done by hand ([`Run::mark_done`]) counts as
/// ending at its current attempt's stage, as a Stop there would.
pub(crate) fn may_leave_a_rebase(bp: &Blueprint, run: &Run) -> bool {
    let stage = match &run.state {
        RunState::Failed { stage, .. } => stage.as_str(),
        RunState::Completed if run.marked_done_at.is_some() => match run.current() {
            Some(a) => a.stage.as_str(),
            None => return false,
        },
        _ => return false,
    };
    bp.conflict_route(stage).is_some() || bp.conflict_source(stage).is_some()
}

/// Whether `run` failed (or was stopped) at a conflict stage of `bp`
/// ([`Blueprint::conflict_source`]): one loaded so may have left its
/// rebase, should the app have quit before aborting it.
pub(crate) fn failed_at_conflict_stage(bp: &Blueprint, run: &Run) -> bool {
    matches!(&run.state, RunState::Failed { stage, .. } if bp.conflict_source(stage).is_some())
}

/// Whether `run`, loaded, may have left a rebase no stage will resolve, to
/// abort once the workspace is built: it failed at a conflict stage
/// ([`failed_at_conflict_stage`]), or openOrchestra quit during a catch-up
/// stage with a conflict route, which may have kept a conflict for a
/// conflict stage that never started (parked as interrupted).
pub(crate) fn rebase_left_on_load(bp: &Blueprint, run: &Run) -> bool {
    let interrupted = match &run.state {
        RunState::NeedsYou { stage, question } => {
            run.is_stalled()
                && bp.conflict_route(stage).is_some()
                && *question == StallCause::Interrupted.question(stage)
        }
        _ => false,
    };
    interrupted || failed_at_conflict_stage(bp, run)
}

/// Whether queued run `run` stays in line while an app job on its task's
/// worktree has not returned (`busy`): a catch-up stage
/// ([`sync_waits_on_jobs`]), and any item, whose launch first puts the
/// worktree on its branch: never while a rebase an earlier item left is
/// being aborted (Mark as done on that item).
pub(crate) fn queued_waits_on_jobs(run: &Run, bp: &Blueprint, busy: bool) -> bool {
    sync_waits_on_jobs(run, bp, busy) || (busy && run.item.is_some())
}

/// Whether `run`'s next launch, its current attempt, is a `sync_base`
/// stage of `bp` that must wait while an app job on its task's worktree
/// has not returned (`busy`): its rebase never races one (an abort, a
/// late job of a stopped attempt).
pub(crate) fn sync_waits_on_jobs(run: &Run, bp: &Blueprint, busy: bool) -> bool {
    busy && run
        .current()
        .is_some_and(|a| foreman_job_of(bp, &a.stage) == Some(ForemanJob::SyncBase))
}

/// Whether an item's cut point may move from `old` to `new` (R31): only
/// forward, onto a commit `old` is under, so a late or stale save never
/// takes the item below's old work for the item's own. An `old` that marks
/// nothing (none, not a commit here, or not in the history of the branch
/// checked out at `dir`, the item's) gives way to any `new`. Restack's own
/// rebase sets the cut point outright instead: the item then sits on
/// `new`, a new history.
pub(crate) fn cut_moves<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    old: Option<&str>,
    new: &str,
) -> bool {
    let Some(old) = old.and_then(|o| git.commit_of(dir, o)) else {
        return true;
    };
    if !git.is_ancestor(dir, &old, "HEAD").unwrap_or(false) {
        return true;
    }
    git.is_ancestor(dir, &old, new).unwrap_or(false)
}

/// The cut point a `sync_base` that `synced` an item onto commit `at` gives
/// the item, whose cut point was `old`: `at`, if the cut point may move
/// there ([`cut_moves`]). After a rebase it always may: `old` is then under
/// `at`, or no longer in the branch's history.
pub(crate) fn synced_cut<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    old: Option<&str>,
    synced: &Synced,
    at: Option<String>,
) -> Option<String> {
    match synced {
        Synced::Rebased | Synced::UpToDate => at.filter(|at| cut_moves(git, dir, old, at)),
        // Not on its base until the rebase finishes.
        Synced::Published(_) | Synced::Conflict { .. } => None,
    }
}

/// Where an item's own commits start in the branch checked out at `dir`
/// (R29, R31): its cut point `cut_from` while that is in the branch's
/// history, moved up to where the branch left `below` (the item below's
/// branch, by its reflog: [`GitWorktrees::fork_point`]) when that is newer,
/// a commit past the cut point and in the branch's history. So it only
/// moves forward: an item moved onto a later commit of the item below (by
/// hand, or by a Restack whose save was lost) does not replay that commit,
/// rewritten since. `None` when there is no cut point or it is not in the
/// branch's history. A git error leaves the cut point as it is.
///
/// `None` too (R33) when that fork point is the item's own: HEAD itself
/// (nothing would be replayed), or a commit `branch`, the item's branch,
/// was once at by its reflog. The branch below held it only by mistake (a
/// fast-forward to the item, undone), and moving from there would drop the
/// item's own commits.
fn own_commits_from<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    branch: &str,
    cut_from: Option<&str>,
    below: Option<&str>,
) -> Option<String> {
    let cut = git.commit_of(dir, cut_from?)?;
    if !git.is_ancestor(dir, &cut, "HEAD").unwrap_or(false) {
        return None;
    }
    let fork = below
        .and_then(|b| git.fork_point(dir, b, "HEAD").ok().flatten())
        .filter(|f| {
            *f != cut
                && git.is_ancestor(dir, &cut, f).unwrap_or(false)
                && git.is_ancestor(dir, f, "HEAD").unwrap_or(false)
        });
    if let Some(f) = &fork
        && (git.commit_of(dir, "HEAD").as_ref() == Some(f) || git.reflog_has_entry(dir, branch, f).unwrap_or(true))
    {
        return None;
    }
    Some(fork.unwrap_or(cut))
}

/// The note an action on a run gets while a Restack works its task's
/// worktree.
pub(crate) const RESTACKING_NOTE: &str = "Restack is rebasing this task's branches; try again once it is done";

/// How long each of a Restack's network commands (its fetch, a PR read, a
/// PR base edit) may run before it is killed, as long as a CI read is
/// given.
pub(crate) const RESTACK_STEP_TIMEOUT: Duration = CI_READ_TIMEOUT;

/// How long a Restack's push may run before it is killed: longer, as a
/// pre-push hook may run the tests.
pub(crate) const RESTACK_PUSH_TIMEOUT: Duration = Duration::from_secs(300);

/// How a [`DeadlineRunner`] makes the command for a program and its
/// arguments (tests swap in their own).
/// The config a [`DeadlineRunner::hardened`] git runs with: no hooks, no
/// fsmonitor and no askpass, whatever the repository's config says, the
/// same switches the app's own background git queries use.
const GIT_JOB_HARDENING: &[(&str, &str)] = &[
    ("core.hooksPath", "/dev/null"),
    ("core.fsmonitor", "false"),
    ("core.askPass", ""),
];

/// Give `cmd` (a git) [`GIT_JOB_HARDENING`] through `GIT_CONFIG_COUNT`,
/// after any the environment already sets, so every git it starts (a
/// rebase's own) has it too; and an empty `GIT_ASKPASS`, which git reads
/// as no askpass at all, before `core.askPass` or `SSH_ASKPASS`.
fn harden_git(cmd: &mut std::process::Command) {
    // The count the command will see: its own setting (or removal), else
    // what it inherits from this process.
    let own = cmd
        .get_envs()
        .find(|(key, _)| *key == "GIT_CONFIG_COUNT")
        .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
    let count = match own {
        Some(value) => value,
        None => std::env::var("GIT_CONFIG_COUNT").ok(),
    };
    let first: usize = count.and_then(|n| n.parse().ok()).unwrap_or(0);
    for (i, (key, value)) in GIT_JOB_HARDENING.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{}", first + i), key);
        cmd.env(format!("GIT_CONFIG_VALUE_{}", first + i), value);
    }
    cmd.env("GIT_CONFIG_COUNT", (first + GIT_JOB_HARDENING.len()).to_string());
    cmd.env("GIT_ASKPASS", "");
}

/// The git subcommand in `args`, past git's own options (a read-only
/// query's `--no-optional-locks -c core.pager=cat …` first).
fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            // Options whose value is the next argument.
            "-c" | "-C" => {
                args.next();
            }
            a if a.starts_with('-') => {}
            a => return Some(a),
        }
    }
    None
}

type MakeCommand = std::sync::Arc<dyn Fn(&str, &[&str]) -> std::process::Command + Send + Sync>;

/// Runs network commands (git and gh, prompts off) with a deadline:
/// `limit`, or `push_limit` for a `git push`. A command still running then
/// is killed with everything it started, and fails with an error saying so;
/// clones share which deadline was last hit ([`Self::timed_out`]).
/// [`Self::new`] bounds every command (Restack's network runner, which runs
/// nothing local); [`Self::network_only`] bounds only a push, a fetch, an
/// `ls-remote` and `gh`, and leaves local git (a rebase, a checkout and its
/// hooks) unbounded.
///
/// On Unix each command runs in a process group of its own, and the whole
/// group is killed (`SIGKILL` to the group), hooks and remote helpers with
/// it. On Windows the tree is killed with `taskkill /T` and the command
/// with [`std::process::Child::kill`]; a process that left the tree (a
/// detached launcher or hook) may outlive it there.
#[derive(Clone)]
pub(crate) struct DeadlineRunner {
    limit: Duration,
    push_limit: Duration,
    killed: std::sync::Arc<std::sync::Mutex<Option<Duration>>>,
    make: MakeCommand,
    /// Checked before every command when set ([`Self::linked`]).
    link: Option<std::sync::Arc<GitLink>>,
    /// Only network commands have a deadline; any other runs unbounded.
    network_only: bool,
    /// Git runs with no repo-configured program ([`Self::hardened`]).
    hardened: bool,
}

impl DeadlineRunner {
    /// Restack's own: [`RESTACK_STEP_TIMEOUT`], and
    /// [`RESTACK_PUSH_TIMEOUT`] for a push.
    pub(crate) fn new() -> Self {
        let mut runner = Self::with_command(RESTACK_STEP_TIMEOUT, |program, args| {
            let mut cmd = os_compat::process::command(program);
            cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
            cmd
        });
        runner.push_limit = RESTACK_PUSH_TIMEOUT;
        runner
    }

    /// Every command, a push too, given `limit`, made with `make`.
    fn with_command(
        limit: Duration,
        make: impl Fn(&str, &[&str]) -> std::process::Command + Send + Sync + 'static,
    ) -> Self {
        DeadlineRunner {
            limit,
            push_limit: limit,
            killed: Default::default(),
            make: std::sync::Arc::new(make),
            link: None,
            network_only: false,
            hardened: false,
        }
    }

    /// The factory jobs' own: a push gets [`RESTACK_PUSH_TIMEOUT`], a
    /// fetch, an `ls-remote` and every `gh` call [`RESTACK_STEP_TIMEOUT`],
    /// and every other command, local git above all, runs unbounded.
    pub(crate) fn network_only() -> Self {
        let mut runner = Self::new();
        runner.network_only = true;
        runner
    }

    /// Archived tasks' Restore's: [`Self::network_only`] (its `ls-remote`
    /// and fetch of a branch only origin has are bounded, its `worktree add`
    /// is not), with no askpass either, so a remote wanting credentials
    /// fails instead of waiting on a prompt nobody sees. The user's own
    /// hooks still run, as for a new task's `worktree add`.
    pub(crate) fn restore() -> Self {
        let mut runner = Self::network_only();
        let make = runner.make.clone();
        runner.make = std::sync::Arc::new(move |program, args| {
            let mut cmd = make(program, args);
            cmd.env("GIT_ASKPASS", "");
            cmd
        });
        runner
    }

    /// This runner, with git's hooks, fsmonitor and askpass off when `on`
    /// ([`GIT_JOB_HARDENING`]), for git and for the git gh runs. For an `unattended` run's jobs: a
    /// repository's own config and hooks can be written by its agent or
    /// arrive with the repo, and nobody watches what they run. Off, git
    /// keeps the user's hooks (pre-push checks, git-lfs).
    pub(crate) fn hardened(mut self, on: bool) -> Self {
        self.hardened = on;
        self
    }

    /// This runner, refusing every command once the worktree's git link
    /// is not `link` ([`GitLink::check`]).
    pub(crate) fn linked(mut self, link: std::sync::Arc<GitLink>) -> Self {
        self.link = Some(link);
        self
    }

    /// The deadline a command was killed at since this was last asked, if
    /// one was; it is asked once per failure, and once before a Restack's
    /// fetch, so an earlier kill (a forge's `gh --version` probe) never
    /// reads as the fetch's.
    fn timed_out(&self) -> Option<Duration> {
        self.killed.lock().ok()?.take()
    }

    /// Why a failed `what` (`the push`) failed when a command was killed
    /// at its deadline, else `None`.
    fn timed_out_note(&self, what: &str) -> Option<String> {
        self.timed_out()
            .map(|limit| format!("{what} did not finish within {} s", limit.as_secs()))
    }

    /// The deadline of `program` with `args`: a `git push`'s, and a
    /// `gh pr create` or `gh pr edit` that attaches files, is
    /// `push_limit`; with [`Self::network_only`], a command that is not a
    /// network one has none.
    fn limit_for(&self, program: &str, args: &[&str]) -> Option<Duration> {
        let git = program == "git";
        let sub = if git { git_subcommand(args) } else { None };
        if sub == Some("push") {
            return Some(self.push_limit);
        }
        // A PR create or edit that uploads attachments may take as long as
        // a push.
        let attaching = program == "gh"
            && args.first() == Some(&"pr")
            && matches!(args.get(1), Some(&"create" | &"edit"))
            && args.contains(&"--attach");
        if attaching {
            return Some(self.push_limit);
        }
        let network = program == "gh" || matches!(sub, Some("fetch" | "ls-remote"));
        (!self.network_only || network).then_some(self.limit)
    }

    /// Run `program` with `args` in `cwd`, killed at its deadline. Its
    /// output is read on threads of its own, so a full pipe never holds it
    /// up; once it exits, its output is waited for a second at most, so a
    /// helper it left behind holding the pipes open never holds Restack.
    fn bounded(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<(Option<i32>, String, String)> {
        use std::io::Read;
        super::factory_link::check_link(self.link.as_deref())?;
        let limit = self.limit_for(program, args);
        let mut cmd = (self.make)(program, args);
        // gh runs git itself (`gh pr create` checks the worktree with `git
        // status`), and its git inherits this environment.
        if self.hardened && matches!(program, "git" | "gh") {
            harden_git(&mut cmd);
        }
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        os_compat::process::own_process_group(&mut cmd);
        let start = Instant::now();
        let mut child = cmd.spawn()?;
        let read = |pipe: Option<Box<dyn Read + Send>>| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut text = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut text);
                }
                let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
            });
            rx
        };
        let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        loop {
            if let Some(status) = child.try_wait()? {
                let until = Instant::now() + Duration::from_secs(1);
                let left = || until.saturating_duration_since(Instant::now());
                let out = stdout.recv_timeout(left()).unwrap_or_default();
                let err = stderr.recv_timeout(left()).unwrap_or_default();
                return Ok((status.code(), out, err));
            }
            if limit.is_some_and(|limit| start.elapsed() >= limit) {
                let limit = limit.unwrap_or_default();
                os_compat::process::kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                if let Ok(mut killed) = self.killed.lock() {
                    *killed = Some(limit);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("`{program}` did not finish within {} s and was stopped", limit.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl worktrees::CommandRunner for DeadlineRunner {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<worktrees::CommandOutput> {
        let (status, stdout, stderr) = self.bounded(cwd, program, args)?;
        Ok(worktrees::CommandOutput { status, stdout, stderr })
    }
}

impl forge::CommandRunner for DeadlineRunner {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<forge::CommandOutput> {
        let (status, stdout, stderr) = self.bounded(cwd, program, args)?;
        Ok(forge::CommandOutput { status, stdout, stderr })
    }
}

/// The cut points a Restack noted (`done`), by run: `ids` are the items'
/// numbers and run ids. Kept whether or not it stopped, as each item's is
/// noted once it sits on its base.
pub(crate) fn restack_cut_updates(ids: &[(u32, String)], done: &Result<Restacked, String>) -> Vec<(String, String)> {
    let Ok(done) = done else {
        return Vec::new();
    };
    done.cut
        .iter()
        .filter_map(|(k, cut)| {
            let id = ids.iter().find(|(i, _)| i == k)?.1.clone();
            Some((id, cut.clone()))
        })
        .collect()
}

/// The end of a Restack of task `task_id` (named `task`), which has
/// returned, so nothing of it can still touch the worktree: it no longer
/// holds the task's runs back, and the note it leaves, with whether it is
/// a failure's.
pub(crate) fn restack_ended(
    restacking: &mut std::collections::HashSet<String>,
    task_id: &str,
    task: &str,
    done: &Result<Restacked, String>,
) -> (String, bool) {
    restacking.remove(task_id);
    restack_note(task, done)
}

/// What a Restack did: the items it rebased, the items it pushed (with
/// `--force-with-lease`), the items whose PR it pointed at a new base,
/// when it stopped early, the item it stopped at with why, and why the
/// worktree could not go back to its branch, should that ever fail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Restacked {
    pub rebased: Vec<u32>,
    pub pushed: Vec<u32>,
    pub retargeted: Vec<u32>,
    /// The PRs it pointed at a new base, in order: each one's URL and
    /// that base.
    pub based: Vec<(String, String)>,
    /// Each item's new cut point (R29): the commit it now sits on, for its
    /// run's `cut_from`, whether or not its push went through.
    pub cut: Vec<(u32, String)>,
    pub stopped: Option<(u32, String)>,
    pub not_back: Option<String>,
}

/// The note Restack stops at item `k` with when its branch has commits on
/// the remote that are not here (R15).
pub(crate) fn remote_only_note(k: u32) -> String {
    format!("item {k}'s branch has commits on the remote that aren't here; bring them in and Restack")
}

/// The note Restack stops at item `k` with when nothing tells its own
/// commits from the old ones of the item below (R29, R31): its run has no
/// cut point, or that point is not in its history; a merge is among the
/// commits it would replay; or, just above a merged item, they start on
/// commits its branch gained after the merge ([`restack_from`]).
pub(crate) fn unclear_base_note(k: u32) -> String {
    format!("item {k}'s base can't be told apart from the item below's old work; rebase it by hand and Restack")
}

/// The note Restack stops at item `k` with when its push failed, with
/// git's `stderr`: the lease refused it (the branch changed on the remote
/// after Restack's fetch), or it failed some other way.
pub(crate) fn push_refused_note(k: u32, stderr: &str) -> String {
    if stderr.contains("stale info") || stderr.contains("[rejected]") {
        format!(
            "item {k}'s branch changed on the remote while Restack ran; it is rebased here but not pushed: {stderr}"
        )
    } else {
        format!("item {k}'s branch is rebased here but could not be pushed: {stderr}")
    }
}

/// Restack the items of the chain on task branch `task_branch` in the
/// worktree at `dir`: `items` are each item's number, the PR its run
/// opened and its cut point. Local git runs through `git`; the fetch and
/// pushes through `net`, and `forge` (which should run on `net` too), each
/// killed at its deadline. Fetches once, first, then reads each PR's state
/// and each branch's tip, brings each branch that is only behind its
/// remote up to it (a fast-forward, R23), then follows [`restack_plan`].
/// Each step switches to the item's branch and, by R15, R17, R29 and R31:
/// - stops when its branch on the remote has commits with no equivalent
///   here past the nearest merged PR below ([`remote_only_note`]);
/// - rebases it onto its base's commit, replaying only its own commits
///   (`git rebase --onto <base> <cut point>`, the cut point moved up to
///   where it left the item below when that is newer, [`restack_from`], so
///   neither a squash-merged PR below nor the item below's old commits are
///   replayed again), or stops when nothing tells them apart
///   ([`unclear_base_note`]); and notes its new cut point (`cut`): that
///   commit, set outright after a rebase, else only moved forward;
/// - pushes it with `--force-with-lease` when it is on the remote and
///   differs from it (a refusal stops it, [`push_refused_note`]);
/// - points its PR at its new base when the PR below merged.
///
/// The first conflict, refusal, failure or command killed at its deadline
/// stops it at that item, nothing above rebased or pushed (a conflict's
/// rebase aborted; a fast-forward made before the plan stays). The
/// worktree goes back to the branch it was on, whatever happened. `Err`
/// before anything was touched: a worktree with changes,
/// not on a branch, with no remote to fetch, a fetch that failed, or a PR
/// whose state could not be read.
pub(crate) fn restack<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    net: &DeadlineRunner,
    forge: &impl Forge,
    dir: &Path,
    task_branch: &str,
    items: &[RestackItem],
) -> Result<Restacked, String> {
    if let Err(e) = git.exclude_locally(dir, &[".harness/"]) {
        log::warn!("could not exclude .harness/ in {}: {e}", dir.display());
    }
    let home = git.current_branch(dir).map_err(|e| git_note(&e))?;
    if home == "HEAD" {
        return Err("the worktree is not on a branch".to_string());
    }
    if !git.is_clean(dir).map_err(|e| git_note(&e))? {
        return Err(DIRTY_TREE_NOTE.to_string());
    }
    let remote = git
        .default_remote(dir)
        .ok_or_else(|| "the repository has no remote to fetch from".to_string())?;
    let default = git.default_branch(dir).map_err(|e| git_note(&e))?;
    let net_git = GitWorktrees::new(net.clone());
    // A kill before this one (say, of the forge's `gh --version` probe) is
    // not the fetch's.
    let _ = net.timed_out();
    // The one fetch: every branch tip and PR state below is read after it.
    if let Err(e) = net_git.fetch(dir, &remote) {
        return Err(net.timed_out_note("the fetch").unwrap_or_else(|| git_note(&e)));
    }
    let mut prs = Vec::with_capacity(items.len());
    // Each PR's base as read: one already on its new base is not pointed
    // there again.
    let mut pr_bases = std::collections::HashMap::new();
    for RestackItem { k, pr_url, cut_from } in items {
        // A PR not found is not merged; one that cannot be read stops it
        // before anything moves, as a merged one taken for open would be
        // rebased and its next left on it.
        let (merged, merged_head) = match pr_url.as_deref().map(|url| forge.pr_head_checks(dir, url)) {
            None | Some(Ok(None)) => (false, None),
            Some(Ok(Some(pr))) => {
                let merged = pr.state == forge::PrState::Merged;
                let head = Some(pr.head.trim().to_string()).filter(|h| merged && !h.is_empty());
                let base = pr.base.trim();
                if !base.is_empty() {
                    pr_bases.insert(*k, base.to_string());
                }
                (merged, head)
            }
            Some(Err(e)) => {
                return Err(net
                    .timed_out_note(&format!("reading the PR of item {k}"))
                    .unwrap_or_else(|| format!("could not read the PR of item {k}: {}", forge_error_text(&e))));
            }
        };
        prs.push((*k, pr_url.clone(), merged, merged_head, cut_from.clone()));
    }
    // Every tip before anything moves: a merged item's is where the item
    // above looks for remote-only commits past (R17).
    let branches: Vec<ItemBranch> = prs
        .into_iter()
        .map(|(k, pr_url, merged, merged_head, cut_from)| {
            let branch = ::factory::item_branch(task_branch, k);
            let tip = git.commit_of(dir, &format!("refs/heads/{branch}"));
            ItemBranch {
                k,
                exists: tip.is_some(),
                branch,
                merged,
                pr_url,
                tip,
                merged_head,
                cut_from,
            }
        })
        .collect();
    // R23: a branch only behind its remote (a commit made on GitHub) is
    // brought up to it, rewriting nothing, so the item above is moved onto
    // the change. A diverged branch is left to R15's stop.
    for item in branches.iter().filter(|i| i.exists) {
        let tracking = format!("refs/remotes/{remote}/{}", item.branch);
        if let Err(e) = git.fast_forward(dir, &item.branch, &tracking) {
            log::warn!("could not bring {} up to {remote}: {}", item.branch, git_note(&e));
        }
    }
    let mut done = Restacked::default();
    for step in restack_plan(&branches) {
        let net = (&net_git, net);
        let pr_base = pr_bases.get(&step.k).map(String::as_str);
        if let Err(note) = restack_step(git, net, forge, dir, (&remote, &default), &step, pr_base, &mut done) {
            done.stopped = Some((step.k, note));
            break;
        }
    }
    if git.current_branch(dir).ok().as_deref() != Some(home.as_str())
        && let Err(e) = git.switch(dir, &home)
    {
        done.not_back = Some(format!(
            "could not switch back to \u{2018}{home}\u{2019}: {}",
            git_note(&e)
        ));
    }
    Ok(done)
}

/// One step of [`restack`], noted in `done` as it goes: `remote` and its
/// `default` branch; `pr_base`, the base the item's PR had when read.
/// `Err` is why it stopped at this item.
#[allow(clippy::too_many_arguments)]
fn restack_step<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    (net_git, net): (&GitWorktrees<DeadlineRunner>, &DeadlineRunner),
    forge: &impl Forge,
    dir: &Path,
    (remote, default): (&str, &str),
    step: &RestackStep,
    pr_base: Option<&str>,
    done: &mut Restacked,
) -> Result<(), String> {
    let k = step.k;
    let (onto, onto_ref, base) = match &step.onto {
        RestackOnto::Branch(b) => (b.clone(), format!("refs/heads/{b}"), b.clone()),
        RestackOnto::Default => (
            format!("{remote}/{default}"),
            format!("refs/remotes/{remote}/{default}"),
            default.to_string(),
        ),
    };
    // The commit it goes onto, by the base's full name (a tag named like it
    // is not it), resolved once: the rebase, and the cut point noted after,
    // are exactly this commit (R31).
    let at = git
        .commit_of(dir, &onto_ref)
        .ok_or_else(|| format!("could not find {onto}"))?;
    let local = format!("refs/heads/{}", step.branch);
    let on_remote = git.commit_of(dir, &format!("refs/remotes/{remote}/{}", step.branch));
    git.switch(dir, &step.branch).map_err(|e| git_note(&e))?;
    // R15: commits that are only on the remote (a review's suggestion, an
    // "Update branch", a push from elsewhere) are never pushed over. The
    // remote's work counts as here when this branch once held it (R20: its
    // reflog shows it, so the rewrite of it was ours), or when every commit
    // of it has an equivalent here, past the nearest merged PR below when
    // the remote branch still holds it (R17: that PR's own commits went in
    // squashed, so none of them has an equivalent here).
    if let (Some(r), Some(p)) = (&on_remote, git.commit_of(dir, &local))
        && !git.is_ancestor(dir, r, &p).map_err(|e| git_note(&e))?
        && !git.reflog_holds(dir, &step.branch, r).map_err(|e| git_note(&e))?
    {
        let limit = step
            .merged_below
            .iter()
            .find(|m| git.commit_of(dir, m).is_some())
            .filter(|m| git.is_ancestor(dir, m, r).unwrap_or(false));
        if !git.cherry(dir, &p, r, limit.map(String::as_str)).map_err(|e| git_note(&e))?.is_empty() {
            return Err(remote_only_note(k));
        }
    }
    // Already on its base: nothing to replay, so no base to find.
    let outcome = if git.is_ancestor(dir, &at, "HEAD").map_err(|e| git_note(&e))? {
        worktrees::RebaseOutcome::UpToDate
    } else {
        match restack_from(git, dir, step, &at)?.as_deref() {
            Some(from) => git.rebase_onto_from(dir, &at, from),
            None => git.rebase_onto(dir, &at),
        }
        .map_err(|e| git_note(&e))?
    };
    // The item now sits on its base: everything past it is its own (R29).
    // Noted before the push, so it is kept even if the push fails. Rebased,
    // it is a new history, and the cut point is set outright; already
    // there, it only moves forward (R31).
    let cut = match outcome {
        worktrees::RebaseOutcome::Conflict { files } => return Err(sync_conflict_note(&onto, &files)),
        worktrees::RebaseOutcome::UpToDate => cut_moves(git, dir, step.cut_from.as_deref(), &at),
        worktrees::RebaseOutcome::Rebased => {
            done.rebased.push(k);
            true
        }
    };
    if cut && step.cut_from.as_ref() != Some(&at) {
        done.cut.push((k, at));
    }
    // Pushed when it is on the remote and differs from it: everything the
    // remote has that is not here has its equivalent here (checked above).
    if let Some(r) = &on_remote
        && git.commit_of(dir, &local).as_ref() != Some(r)
    {
        // Leased on `r`, the tip examined above: the remote-tracking ref may
        // have moved since (every worktree's fetches move it), to commits
        // this step never looked at.
        if let Err(e) = net_git.push_force_with_lease(dir, remote, &step.branch, r) {
            return Err(net
                .timed_out_note("the push")
                .unwrap_or_else(|| push_refused_note(k, &git_note(&e))));
        }
        done.pushed.push(k);
    }
    if let Some(url) = step.retarget.as_ref().filter(|_| pr_base != Some(base.as_str())) {
        if let Err(e) = forge.edit_pr_base(dir, url, &base) {
            return Err(net
                .timed_out_note("the PR base edit")
                .unwrap_or_else(|| forge_error_text(&e)));
        }
        done.retargeted.push(k);
        done.based.push((url.clone(), base));
    }
    Ok(())
}

/// The commit above which `step`'s item has its own commits, the ones a
/// rebase onto `at` (the commit of its base) replays (R29, R31): its run's
/// cut point, or where it left the item below when that is newer
/// ([`own_commits_from`]). Item 1 replays everything the default branch
/// lacks, the idea's spec and plan included (`None`, a plain rebase, R30).
/// `Err` (the note to stop at it with, [`unclear_base_note`]) when nothing
/// tells the item's own work from the old work of the item below:
/// - there is no cut point (a run from before they were kept), or it is
///   not in the item's history;
/// - a merge is among the commits past its cut point (GitHub's "Update
///   branch"): a rebase flattens it, replaying with it the commits of the
///   item below it brought in, which may have been rewritten since;
/// - just above a merged item, those commits start past the head its PR
///   merged at, on commits the default branch lacks: commits its branch
///   gained after the merge, which the rebase would drop.
fn restack_from<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
    step: &RestackStep,
    at: &str,
) -> Result<Option<String>, String> {
    if step.k == 1 {
        return Ok(None);
    }
    let unclear = || unclear_base_note(step.k);
    let from = own_commits_from(git, dir, &step.branch, step.cut_from.as_deref(), step.below.as_deref()).ok_or_else(unclear)?;
    // Past the cut point as recorded, which `from` is at or past.
    let cut = step.cut_from.as_deref().unwrap_or(&from);
    if git.has_merge_between(dir, cut, "HEAD").unwrap_or(true) {
        return Err(unclear());
    }
    let late = step
        .merged_head
        .as_deref()
        .and_then(|h| git.commit_of(dir, h))
        .is_some_and(|head| {
            head != from
                && git.is_ancestor(dir, &head, &from).unwrap_or(true)
                && !git.is_ancestor(dir, &from, at).unwrap_or(false)
        });
    if late {
        return Err(unclear());
    }
    Ok(Some(from))
}

/// The note a Restack of task `task` leaves, and whether it is a failure's.
/// Once it went through: `Restack: ` and what it did (`rebased and pushed
/// items 2 and 3; based PR #5 on main`), or `Restack: the stack is
/// already up to date`. Where it stopped: what it did, then the item it
/// stopped at and why, under the task's name.
pub(crate) fn restack_note(task: &str, done: &Result<Restacked, String>) -> (String, bool) {
    let done = match done {
        Ok(done) => done,
        Err(why) => return (format!("‘{task}’: Restack did not start: {why}"), true),
    };
    let parts = restack_done_list(done);
    let mut note = match (&done.stopped, parts.is_empty()) {
        (None, true) => "Restack: the stack is already up to date".to_string(),
        (None, false) => format!("Restack: {}", parts.join("; ")),
        (Some((k, why)), true) => format!("‘{task}’: Restack stopped at item {k}: {why}"),
        (Some((k, why)), false) => format!(
            "‘{task}’: Restack {}, then stopped at item {k}: {why}",
            parts.join("; ")
        ),
    };
    if let Some(why) = &done.not_back {
        note.push_str(&format!("; {why}"));
    }
    (note, done.stopped.is_some() || done.not_back.is_some())
}

/// What a Restack did, part by part: `rebased and pushed items 2 and 3`,
/// `rebased item 1`, `pushed item 4` (a push of a branch rebased earlier,
/// whose push failed then), `based PR #5 on main`.
fn restack_done_list(done: &Restacked) -> Vec<String> {
    let items = |ks: &[u32]| {
        let s = if ks.len() == 1 { "" } else { "s" };
        let ks: Vec<String> = ks.iter().map(u32::to_string).collect();
        format!("item{s} {}", and_list(&ks))
    };
    let pushed = |k: &u32| done.pushed.contains(k);
    let both: Vec<u32> = done.rebased.iter().copied().filter(pushed).collect();
    let rebased_only: Vec<u32> = done.rebased.iter().copied().filter(|k| !pushed(k)).collect();
    let pushed_only: Vec<u32> = done
        .pushed
        .iter()
        .copied()
        .filter(|k| !done.rebased.contains(k))
        .collect();
    let mut parts = Vec::new();
    if !both.is_empty() {
        parts.push(format!("rebased and pushed {}", items(&both)));
    }
    if !rebased_only.is_empty() {
        parts.push(format!("rebased {}", items(&rebased_only)));
    }
    if !pushed_only.is_empty() {
        parts.push(format!("pushed {}", items(&pushed_only)));
    }
    // The PRs pointed at a new base, by base, in order: `PR #5`, `PRs #5
    // and #7`, or by item for a URL with no number.
    let mut bases: Vec<&str> = Vec::new();
    for (_, base) in &done.based {
        if !bases.contains(&base.as_str()) {
            bases.push(base);
        }
    }
    for base in bases {
        let prs: Vec<(Option<u64>, u32)> = done
            .based
            .iter()
            .zip(&done.retargeted)
            .filter(|((_, b), _)| b == base)
            .map(|((url, _), k)| (super::factory_board::pr_number(url), *k))
            .collect();
        let named = if prs.iter().all(|(n, _)| n.is_some()) {
            let s = if prs.len() == 1 { "" } else { "s" };
            let ns: Vec<String> = prs.iter().filter_map(|(n, _)| n.map(|n| format!("#{n}"))).collect();
            format!("PR{s} {}", and_list(&ns))
        } else {
            let s = if prs.len() == 1 { "" } else { "s" };
            let ks: Vec<u32> = prs.iter().map(|(_, k)| *k).collect();
            format!("the PR{s} of {}", items(&ks))
        };
        parts.push(format!("based {named} on {base}"));
    }
    parts
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The ref a run that is not an item (and item 1) catches up with:
/// `<remote>/<default branch>`, with the remote. `None` without a remote.
pub(crate) fn default_base<R: worktrees::CommandRunner>(
    git: &GitWorktrees<R>,
    dir: &Path,
) -> Option<(String, String)> {
    let remote = git.default_remote(dir)?;
    let default = git.default_branch(dir).ok()?;
    let base = format!("{remote}/{default}");
    Some((remote, base))
}

/// A forge error as the run bar and its note show it.
pub(crate) fn forge_error_text(e: &forge::ForgeError) -> String {
    match e {
        forge::ForgeError::Unavailable => {
            "the GitHub CLI (gh) is not installed or not signed in".to_string()
        }
        other => other.to_string(),
    }
}

/// The link a note shows for `pr`: its URL, else its number.
fn pr_link(pr: &forge::PrInfo) -> String {
    pr.url.clone().unwrap_or_else(|| format!("#{}", pr.number))
}

/// The branch's pull request when it is still open (a draft counts).
fn live_pr(found: Result<Option<forge::PrInfo>, forge::ForgeError>) -> Option<String> {
    live_pr_info(found).map(|pr| pr_link(&pr))
}

/// [`live_pr`]'s pull request itself.
fn live_pr_info(found: Result<Option<forge::PrInfo>, forge::ForgeError>) -> Option<forge::PrInfo> {
    found
        .ok()
        .flatten()
        .filter(|pr| matches!(pr.state, forge::PrState::Open | forge::PrState::Draft))
}

/// What a PR job asks of its runner's deadlines: [`DeadlineRunner`]'s, or
/// none (`()`, in tests).
trait Deadlines {
    /// Forget a deadline hit before now.
    fn clear(&self);
    /// Why `what` failed when a command was killed at its deadline.
    fn note(&self, what: &str) -> Option<String>;
}

impl Deadlines for DeadlineRunner {
    fn clear(&self) {
        let _ = self.timed_out();
    }

    fn note(&self, what: &str) -> Option<String> {
        self.timed_out_note(what)
    }
}

impl Deadlines for () {
    fn clear(&self) {}

    fn note(&self, _: &str) -> Option<String> {
        None
    }
}

/// Open the handoff's draft PR, or take the one already open for the
/// branch: an earlier handoff may have opened it before failing (or before
/// the app quit), or the user opened it by hand. A failed create is checked
/// once more, since gh may have opened the PR and failed after.
#[cfg(test)]
fn open_or_find_pr(
    forge: &impl Forge,
    cwd: &Path,
    req: &forge::CreatePrRequest,
) -> Result<String, String> {
    open_or_find_pr_with(forge, cwd, req, false, &()).map(|opened| opened.url)
}

/// The PR [`open_or_find_pr_with`] opened or found: its link, the
/// attachments that did not reach it, why its proof could not be updated,
/// if it could not, the note for a PR the owner opened whose body was
/// left as it is, and whether the request's body went to the PR.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opened {
    url: String,
    failed: Vec<PathBuf>,
    note: Option<String>,
    kept: Option<&'static str>,
    body_sent: bool,
}

/// The note for proof added to a PR the owner opened by hand, whose body
/// the factory leaves as it is (R25).
pub(crate) const KEPT_THEIR_BODY: &str = "added proof to a PR you opened; its description was left as you wrote it";

/// The note for a PR the owner opened by hand when there was no proof file
/// to add to it: nothing was changed.
pub(crate) const FOUND_THEIR_PR: &str = "found a PR you opened; its description was left as you wrote it";

/// [`open_or_find_pr`], with the PR's link and the attachments of `req`
/// that did not reach it: a create's failed uploads, or every one when the
/// create failed and the PR was found after. With `edit` (a run that
/// verified), a PR already open gets `req`'s
/// attachments ([`Forge::edit_pr_proof`]), and `req`'s body too when its
/// own body, read first, carries any factory run's footer
/// ([`FACTORY_FOOTER_MARK`], R25, R27). A PR the owner opened
/// (or whose body could not be read) keeps its body: gh appends the files
/// to it, the `kept` note saying so, and nothing is sent when there is no
/// file. An edit that fails leaves the PR as it was and the stage goes on,
/// every attachment not attached and the `note` saying why. `net`'s
/// deadlines name what was killed: a create (whose note replaces its own
/// error) or the edit.
fn open_or_find_pr_with(
    forge: &impl Forge,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    edit: bool,
    net: &impl Deadlines,
) -> Result<Opened, String> {
    let all = || req.attach.iter().map(|a| a.path.clone()).collect::<Vec<_>>();
    let opened = |url: String, failed: Vec<PathBuf>, body_sent: bool| Opened {
        url,
        failed,
        note: None,
        kept: None,
        body_sent,
    };
    if let Some(pr) = live_pr_info(forge.pr_for_branch(cwd, &req.branch)) {
        if !edit {
            return Ok(opened(pr_link(&pr), Vec::new(), false));
        }
        let target = pr.url.clone().unwrap_or_else(|| pr.number.to_string());
        net.clear();
        let ours = forge
            .pr_body(cwd, &target)
            .inspect_err(|e| log::warn!("factory: could not read the PR's body, so it is left as it is: {e}"))
            .is_ok_and(|body| body.contains(FACTORY_FOOTER_MARK));
        // A read killed at its deadline is not the edit's.
        net.clear();
        if !ours && req.attach.is_empty() {
            return Ok(Opened {
                kept: Some(FOUND_THEIR_PR),
                ..opened(pr_link(&pr), Vec::new(), false)
            });
        }
        let body = ours.then_some(req.body.as_str());
        return Ok(match forge.edit_pr_proof(cwd, &target, body, &req.attach) {
            Ok(failed) => Opened {
                kept: (!ours).then_some(KEPT_THEIR_BODY),
                ..opened(pr_link(&pr), failed, ours)
            },
            Err(e) => {
                let why = net.note("it").unwrap_or_else(|| forge_error_text(&e));
                Opened {
                    note: Some(format!("couldn't update the PR's proof ({why})")),
                    ..opened(pr_link(&pr), all(), false)
                }
            }
        });
    }
    net.clear();
    match forge.create_pr(cwd, req) {
        Ok(pr) => Ok(opened(pr_link(&pr), pr.attach_failed, true)),
        Err(e) => {
            let note = net.note("opening the PR");
            live_pr(forge.pr_for_branch(cwd, &req.branch))
                .map(|url| opened(url, all(), false))
                .ok_or_else(|| note.unwrap_or_else(|| forge_error_text(&e)))
        }
    }
}

/// The PR body `body` (as GitHub has it now, after a partial upload
/// rewrote the references to the files that uploaded) with each of
/// `failed`'s files taken out of the Proof section, its caption and its
/// image reference (which would show a broken image), and named on a
/// `Not attached: <path>: <why>` line instead, at the end of the section.
/// The text is otherwise kept as it is, line endings made `\n`.
fn without_failed_uploads(body: &str, failed: &[&ProofItem], why: &str) -> String {
    let mut lines: Vec<String> = body.lines().map(String::from).collect();
    let mut moved = Vec::new();
    for item in failed {
        let reference = format!("]({})", body_ref(&item.file.path));
        let Some(at) = lines
            .iter()
            .position(|l| l.trim_start().starts_with("![") && l.trim_end().ends_with(&reference))
        else {
            continue;
        };
        lines.remove(at);
        if at > 0 && lines[at - 1] == format!("- {}", item.caption) {
            lines.remove(at - 1);
        }
        moved.push(format!("- Not attached: {}: {why}", item.listed));
    }
    if moved.is_empty() {
        return body.to_string();
    }
    // Before the blank lines that end the Proof section.
    let risk = lines.iter().position(|l| l == "## Merge risk").unwrap_or(lines.len());
    let mut at = risk;
    while at > 0 && lines[at - 1].trim().is_empty() {
        at -= 1;
    }
    lines.splice(at..at, moved);
    let mut text = lines.join("\n");
    if body.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Why a proof file the PR create or edit could not upload is not attached.
const UPLOAD_FAILED: &str = "the upload failed";

/// What a PR job hands its run that verified, beside the request: its
/// proof, and the same request with nothing attached, for a GitHub CLI
/// that can't attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanProof {
    pub(crate) proof: PrProof,
    pub(crate) unattached: forge::CreatePrRequest,
}

/// The PR a job opens or finds ([`PrPlan::req`]), with the proof of a run
/// that verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrPlan {
    pub(crate) req: forge::CreatePrRequest,
    pub(crate) proof: Option<PlanProof>,
}

/// The PR job's plan: the request `build` makes with `proof`, and for a
/// run that verified, the one it makes with nothing attached
/// ([`CANT_ATTACH`]). `None` when there is nothing to open.
fn pr_plan(
    proof: Option<PrProof>,
    build: impl Fn(Option<&PrProof>) -> Result<Option<forge::CreatePrRequest>, String>,
) -> Result<Option<PrPlan>, String> {
    let Some(req) = build(proof.as_ref())? else {
        return Ok(None);
    };
    let proof = match proof {
        Some(proof) => {
            let unattached = build(Some(&proof.unattached(CANT_ATTACH)))?.unwrap_or_else(|| req.clone());
            Some(PlanProof { proof, unattached })
        }
        None => None,
    };
    Ok(Some(PrPlan { req, proof }))
}

/// What a PR job did: the PR's link, and for a run that verified, what of
/// its proof reached the PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delivered {
    pub(crate) url: String,
    pub(crate) proof: Option<ProofReport>,
}

/// How many proof files reached the PR, the listed paths of those that
/// did not, whether the GitHub CLI here could not attach at all, why the
/// proof of a PR already open (or its body after a partial upload) could
/// not be updated, if it could not, and the note for a PR the owner opened
/// whose body was left as it is ([`KEPT_THEIR_BODY`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProofReport {
    pub(crate) attached: usize,
    pub(crate) not_attached: Vec<String>,
    pub(crate) cant_attach: bool,
    pub(crate) edit_failed: Option<String>,
    pub(crate) kept: Option<&'static str>,
}

impl ProofReport {
    /// What the stage's note adds: [`CANT_ATTACH`], the failed edit and
    /// the owner's body kept.
    pub(crate) fn note(&self) -> Option<String> {
        let notes: Vec<&str> = [self.cant_attach.then_some(CANT_ATTACH), self.edit_failed.as_deref(), self.kept]
            .into_iter()
            .flatten()
            .collect();
        (!notes.is_empty()).then(|| notes.join("; "))
    }
}

/// Open `req`'s PR or update the open one ([`open_or_find_pr_with`]),
/// attaching the files of `plan`'s proof when the GitHub CLI can
/// ([`Forge::supports_attach`], asked only when there are files): when it
/// can't, the request with nothing attached goes instead, its body naming
/// each file not attached ([`CANT_ATTACH`]). When some files of a body it
/// sent did not upload, the body is edited once more without them
/// ([`rewrite_after_partial_upload`]).
fn deliver_pr(
    forge: &impl Forge,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    plan: Option<&PlanProof>,
    net: &impl Deadlines,
) -> Result<Delivered, String> {
    let (req, proof, cant_attach) = match plan {
        Some(p) if !p.proof.items.is_empty() => {
            let can = forge.supports_attach();
            if let Some(note) = net.note("checking the GitHub CLI") {
                return Err(note);
            }
            if can {
                (req, Some(p.proof.clone()), false)
            } else {
                (&p.unattached, Some(p.proof.unattached(CANT_ATTACH)), true)
            }
        }
        Some(p) => (req, Some(p.proof.clone()), false),
        None => (req, None, false),
    };
    let Opened {
        url,
        failed,
        mut note,
        kept,
        body_sent,
    } = open_or_find_pr_with(forge, cwd, req, proof.is_some(), net)?;
    let proof = proof.map(|p| {
        let attached = p.items.iter().filter(|i| !failed.contains(&i.file.path)).count();
        // Some uploads failed, and the body names them: it goes again
        // without their references, which would show broken images, so a
        // PR that goes ready has none.
        if body_sent && attached > 0 && !failed.is_empty() {
            let failed_items: Vec<&ProofItem> = p.items.iter().filter(|i| failed.contains(&i.file.path)).collect();
            if let Err(why) = rewrite_after_partial_upload(forge, cwd, &url, &failed_items, net) {
                note.get_or_insert(format!("couldn't take the failed uploads out of the PR's description ({why})"));
            }
        }
        ProofReport {
            attached,
            not_attached: p.not_attached(&failed),
            cant_attach,
            edit_failed: note,
            kept,
        }
    });
    Ok(Delivered { url, proof })
}

/// After a partial upload to the PR at `url`: read its body as it is now
/// and, when it still references any of `failed`, edit it once with those
/// references taken out ([`without_failed_uploads`]), attaching nothing.
fn rewrite_after_partial_upload(
    forge: &impl Forge,
    cwd: &Path,
    url: &str,
    failed: &[&ProofItem],
    net: &impl Deadlines,
) -> Result<(), String> {
    let target = url.trim_start_matches('#');
    net.clear();
    let body = forge
        .pr_body(cwd, target)
        .map_err(|e| net.note("reading the PR").unwrap_or_else(|| forge_error_text(&e)))?;
    let fixed = without_failed_uploads(&body, failed, UPLOAD_FAILED);
    if fixed == body {
        return Ok(());
    }
    net.clear();
    forge
        .edit_pr_proof(cwd, target, Some(&fixed), &[])
        .map(|_| ())
        .map_err(|e| net.note("the edit").unwrap_or_else(|| forge_error_text(&e)))
}

/// Push `cwd`'s branch `req.branch` to the default remote, then open its
/// draft PR (or find the one open, and with `proof` update it), all with
/// `runner`, whose deadlines `net` reports: a push or a `gh` call killed at
/// its deadline fails the stage with a note naming it.
fn push_and_open<R>(
    runner: &R,
    net: &DeadlineRunner,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    proof: Option<&PlanProof>,
) -> Result<Delivered, String>
where
    R: worktrees::CommandRunner + forge::CommandRunner + Clone,
{
    let git = GitWorktrees::new(runner.clone());
    let remote = git
        .default_remote(cwd)
        .ok_or_else(|| "the repository has no remote to push to".to_string())?;
    let _ = net.timed_out();
    git.push(cwd, Some((remote.as_str(), req.branch.as_str())))
        .map_err(|e| net.timed_out_note("the push").unwrap_or_else(|| e.to_string()))?;
    // Building the client probes `gh --version`; one that hangs there
    // leaves every later call "unavailable", so say what hung.
    let forge = GhCli::with_runner(runner.clone()).with_body_file(PR_BODY_FILE);
    if let Some(note) = net.timed_out_note("checking the GitHub CLI") {
        return Err(note);
    }
    // Only a create (or edit) that was itself killed is told as a deadline.
    deliver_pr(&forge, cwd, req, proof, net)
}

/// The commit at `cwd`'s HEAD (`git rev-parse HEAD`), read with `runner`.
fn head_commit(runner: &impl worktrees::CommandRunner, cwd: &Path) -> Result<String, String> {
    let head = runner
        .run(Some(cwd), "git", &["rev-parse", "HEAD"])
        .map_err(|e| e.to_string())?;
    let commit = head.stdout.trim().to_string();
    if head.status != Some(0) || commit.is_empty() {
        return Err(format!("git rev-parse HEAD failed: {}", head.stderr.trim()));
    }
    Ok(commit)
}

/// The change `cwd`'s branch makes on `base`: an id of
/// `git diff <merge-base HEAD base> HEAD`, so a rebase onto a moved base
/// that leaves the change as it was keeps its id, and any commit that
/// changes what the branch does gives a new one. `git patch-id --stable`
/// reads its diff from stdin, which the runner can't give, so the id is
/// its equivalent made here: the diff with no context lines (`-U0`), binary
/// files in full, every `index` line left out and each hunk header cut to
/// `@@` (its line numbers move with the base), hashed with 64-bit FNV-1a,
/// which is the same on every build and platform (the id is saved with
/// the run). Read with `runner`.
pub(crate) fn change_id(
    runner: &impl worktrees::CommandRunner,
    cwd: &Path,
    base: &str,
) -> Result<String, String> {
    let git = |what: &str, args: &[&str]| -> Result<String, String> {
        let out = runner.run(Some(cwd), "git", args).map_err(|e| e.to_string())?;
        if out.status != Some(0) {
            return Err(format!("git {what} failed: {}", out.stderr.trim()));
        }
        Ok(out.stdout)
    };
    if !worktrees::is_safe_ref(base) {
        return Err(format!("refusing to compare with a base named {base:?}"));
    }
    let fork = git("merge-base", &["merge-base", "HEAD", base])?.trim().to_string();
    if fork.is_empty() {
        return Err(format!("git merge-base found nothing in common with {base}"));
    }
    let diff = git(
        "diff",
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--binary",
            "-U0",
            &fork,
            "HEAD",
            "--",
        ],
    )?;
    Ok(change_hash(&diff))
}

/// [`change_id`]'s hash of `diff`.
fn change_hash(diff: &str) -> String {
    let hash = diff
        .lines()
        .filter(|l| !l.starts_with("index "))
        .map(|l| if l.starts_with("@@") { "@@" } else { l })
        .flat_map(|l| l.bytes().chain(std::iter::once(b'\n')))
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// [`change_id`] on `run_base` (an item's base branch), else on the
/// repo's default branch at its remote ([`default_base`]).
fn branch_change<R: worktrees::CommandRunner + Clone>(
    runner: &R,
    cwd: &Path,
    run_base: Option<&str>,
) -> Result<String, String> {
    let base = match run_base {
        Some(base) => base.to_string(),
        None => default_base(&GitWorktrees::new(runner.clone()), cwd)
            .map(|(_, base)| base)
            .ok_or_else(|| "the repository has no remote to compare with".to_string())?,
    };
    change_id(runner, cwd, &base)
}

/// For a CI watch: the commit at `cwd`'s HEAD, after pushing it to
/// `branch` on the default remote (a no-op when the remote is current).
/// `net` reports the deadline `runner` killed the push at, if it did.
fn push_for_watch<R: worktrees::CommandRunner + Clone>(
    runner: &R,
    net: &DeadlineRunner,
    cwd: &Path,
    branch: &str,
) -> Result<String, String> {
    let git = GitWorktrees::new(runner.clone());
    let remote = git
        .default_remote(cwd)
        .ok_or_else(|| "the repository has no remote to push to".to_string())?;
    let commit = head_commit(runner, cwd)?;
    let _ = net.timed_out();
    git.push(cwd, Some((remote.as_str(), branch)))
        .map_err(|e| net.timed_out_note("the push").unwrap_or_else(|| e.to_string()))?;
    Ok(commit)
}

/// How a `watch_ci` stage's start went, off the UI thread.
enum WatchStart {
    /// The branch is pushed at `commit`; `has_workflows`, the repository's
    /// `default` branch and the git `link` guard the polls.
    Pushed {
        commit: String,
        has_workflows: bool,
        default: Option<String>,
        link: std::sync::Arc<GitLink>,
    },
    /// The PR was already merged ([`pr_merged`]): nothing was pushed.
    Merged,
    /// The link or the push failed, with the note.
    Failed(String),
}

/// How a `watch_ci` stage starts, off the UI thread, with git and gh in
/// `cwd` through `runner` (which checks `link`): a PR merged by hand
/// (before a Retry of the watch, or during a round of CI fixes) is not
/// pushed to; else the branch is pushed (`push`), and whether the repo has
/// CI and its default branch are read once. A read or push the link
/// refused fails the start with the link's note.
fn watch_start<R>(
    link: std::sync::Arc<GitLink>,
    runner: R,
    cwd: &Path,
    url: &str,
    push: impl FnOnce(&R) -> Result<String, String>,
) -> WatchStart
where
    R: worktrees::CommandRunner + forge::CommandRunner + Clone,
{
    let read = match guard_read(&link, || GhCli::with_runner(runner.clone()).pr_head_checks(cwd, url)) {
        Ok(read) => read,
        Err(note) => return WatchStart::Failed(note),
    };
    if pr_merged(&read) {
        return WatchStart::Merged;
    }
    let commit = match link.guard(|| push(&runner)) {
        Ok(commit) => commit,
        Err(note) => return WatchStart::Failed(note),
    };
    // Whether the repo has CI: from the PR's base branch on GitHub, never
    // from the worktree the agent works in.
    let mut refused = None;
    let has_workflows = base_workflows(&read, |base| {
        match guard_read(&link, || GhCli::with_runner(runner.clone()).base_has_workflows(cwd, url, base)) {
            Ok(listed) => listed,
            Err(note) => {
                refused = Some(note);
                Ok(true)
            }
        }
    });
    if let Some(note) = refused {
        return WatchStart::Failed(note);
    }
    let default = match guard_read(&link, || GitWorktrees::new(runner).default_branch(cwd).ok()) {
        Ok(default) => default,
        Err(note) => return WatchStart::Failed(note),
    };
    WatchStart::Pushed {
        commit,
        has_workflows,
        default,
        link,
    }
}

/// The ref item 1 of an idea in `cwd` catches up with, read with git
/// through `runner` (which checks `link`): the remote's default branch,
/// else the local one, else `main`. `Err` with the link's note when it
/// refused a read.
fn split_default_ref<R: worktrees::CommandRunner>(link: &GitLink, runner: R, cwd: &Path) -> Result<String, String> {
    link.guard(|| {
        let git = GitWorktrees::new(runner);
        Ok(default_base(&git, cwd)
            .map(|(_, base)| base)
            .or_else(|| git.default_branch(cwd).ok())
            .unwrap_or_else(|| "main".to_string()))
    })
}

/// [`after_verify`] with git through `runner` (which checks `link`). `Err`
/// with the link's note when it refused a read: `after_verify` itself
/// only logs a read that failed.
fn after_verify_guarded<R: worktrees::CommandRunner + Clone>(
    link: &GitLink,
    runner: &R,
    cwd: &Path,
    base: Option<&str>,
    save: Option<&SkillSave>,
    works: bool,
    gotchas: &[String],
) -> Result<AfterVerify, String> {
    link.guard(|| Ok(after_verify(runner, cwd, base, save, works, gotchas)))
}

/// The runner for a factory job's git and gh in a worktree whose link must
/// be `link`: [`DeadlineRunner::network_only`]'s (prompts off; a push killed
/// at 300 s, a fetch or `gh` call at 60 s, local git unbounded), refusing
/// everything once the link is not.
/// `hardened` for an `unattended` run's jobs ([`DeadlineRunner::hardened`]).
fn linked(link: &std::sync::Arc<GitLink>, hardened: bool) -> Linked<DeadlineRunner> {
    Linked::new(DeadlineRunner::network_only().hardened(hardened), link.clone())
}

/// How a mark-ready job runs: in a worktree whose git link must be the one
/// `repo_root` expects, and whose own git config the run's record
/// (`git_config`) ([`expect_link`]); `hardened` for an `unattended` run's
/// ([`linked`]); and for the run's own mark-ready, only while the PR's head
/// on GitHub is still `green`, the commit CI passed on ([`ready_at_head`]).
struct ReadyJob {
    repo_root: Option<PathBuf>,
    git_config: Option<String>,
    hardened: bool,
    green: Option<String>,
}

/// Off the UI thread: take PR `url` out of draft with gh in `cwd`, as `job`
/// says. The error is the note to show.
fn mark_pr_ready(job: ReadyJob, cwd: &Path, url: &str) -> Result<(), String> {
    let link = expect_link(job.repo_root.as_deref(), cwd, job.git_config)?;
    link.guard(|| {
        let runner = linked(&link, job.hardened);
        let net = runner.inner().clone();
        let _ = net.timed_out();
        let forge = GhCli::with_runner(runner);
        if let Some(note) = net.timed_out_note("checking the GitHub CLI") {
            return Err(note);
        }
        ready_at_head(&forge, cwd, url, job.green.as_deref())
            .map_err(|e| net.timed_out_note("marking the PR ready").unwrap_or(e))
    })
}

/// Fail `run`'s running stage for `reason`, the app's own, in worktree
/// `cwd`. A stop for [`super::factory_link::CONFIG_CHANGED_NOTE`] that the
/// app's own check made ([`super::factory_link::take_config_refusal`]) is
/// marked so on the run ([`Run::git_config_refused`]); no text can mark it.
fn foreman_fail(run: &mut Run, cwd: &Path, reason: &str, now: &str) -> Step {
    let step = run.foreman_failed(reason, now);
    // Only a stop this failure made: a run that was not running (stopped
    // meanwhile for another reason) is left as it is.
    if step == Step::Fail
        && reason == super::factory_link::CONFIG_CHANGED_NOTE
        && super::factory_link::take_config_refusal(cwd)
    {
        run.git_config_refused();
    }
    step
}

/// Whether the owner's Retry of `run` takes its worktree's own git config
/// as it is now: only for a run the app's own check stopped because it
/// changed ([`Run::stopped_for_git_config`], [`foreman_fail`]), whose note
/// ([`super::factory_link::CONFIG_CHANGED_NOTE`]) told the owner to check it
/// first. The Retry reads it ([`current_git_config`]) and keeps it as the
/// record before the stage launches. Any other Retry keeps the record, so a
/// change is still refused.
fn retry_takes_git_config(run: &Run) -> bool {
    run.stopped_for_git_config()
}

/// Why a run's own mark-ready left its PR a draft: the PR's head on GitHub
/// is not the commit CI passed on.
pub(crate) const READY_HEAD_MOVED: &str =
    "the PR's head is not the commit CI passed on, so it stays a draft";

/// Take PR `url` out of draft with `forge`, in `cwd`. With `green` (a run's
/// own mark-ready), first read the PR's head from GitHub, never from the
/// worktree: only when it is still `green` is the PR marked ready; a head
/// that moved, no PR or a failed read marks nothing, and nor does an empty
/// `green`, which no head matches. The error is the note.
fn ready_at_head<F: Forge>(forge: &F, cwd: &Path, url: &str, green: Option<&str>) -> Result<(), String> {
    if let Some(green) = green {
        if green.is_empty() {
            return Err(READY_HEAD_MOVED.to_string());
        }
        match forge.pr_head_checks(cwd, url) {
            Ok(Some(seen)) if seen.head == green => {}
            Ok(Some(_)) => return Err(READY_HEAD_MOVED.to_string()),
            Ok(None) => return Err(format!("the PR was not found: {url}")),
            Err(e) => return Err(format!("could not read the PR's head ({})", forge_error_text(&e))),
        }
    }
    forge.mark_ready(cwd, url).map_err(|e| forge_error_text(&e))
}

/// The link a Restack of a task's worktree `dir` runs its git under: its
/// own git config must be what a run of the task recorded (`records`; one
/// of them, as an item's Retry may have taken a new one), and stay so
/// through the Restack. With no record (runs from before they were kept)
/// the worktree may have no config of its own ([`NO_CONFIG`]).
///
/// [`NO_CONFIG`]: super::factory_link::NO_CONFIG
fn restack_link(repo_root: Option<&Path>, dir: &Path, records: &[String]) -> Result<std::sync::Arc<GitLink>, String> {
    use super::factory_link::{CONFIG_CHANGED_NOTE, NO_CONFIG, config_state};
    let link = GitLink::expect(repo_root, dir)?;
    link.check()?;
    let state = link
        .own_git_dir()
        .map(|own| config_state(&own))
        .ok_or_else(|| format!("could not read the git folder of {}", dir.display()))?;
    let known = match records.is_empty() {
        true => state == NO_CONFIG,
        false => records.contains(&state),
    };
    if !known {
        return Err(CONFIG_CHANGED_NOTE.to_string());
    }
    Ok(std::sync::Arc::new(link.with_config(Some(state))))
}

/// [`GitLink::expect`] for a job's background thread, shared by its runners,
/// checking the worktree's own git config against the run's record
/// `git_config` too ([`GitLink::with_config`]). A run with no record takes
/// none ([`NO_CONFIG`]): `run.json` is a file an agent can write, so a
/// record missing from it never lets a config in.
///
/// [`NO_CONFIG`]: super::factory_link::NO_CONFIG
fn expect_link(
    repo_root: Option<&Path>,
    cwd: &Path,
    git_config: Option<String>,
) -> Result<std::sync::Arc<GitLink>, String> {
    let link = GitLink::expect(repo_root, cwd)?;
    let config = git_config.unwrap_or_else(|| super::factory_link::NO_CONFIG.to_string());
    Ok(std::sync::Arc::new(link.with_config(Some(config))))
}

/// The state of `link`'s worktree's own git config now
/// ([`super::factory_link::config_state`]), read once its link checks, as a
/// stage launch reads it.
fn config_now(link: &GitLink) -> Result<String, String> {
    link.check()?;
    link.own_git_dir()
        .map(|own| super::factory_link::config_state(&own))
        .ok_or_else(|| "could not read the worktree's git folder".to_string())
}

/// The record a new run, or an owner's Retry that takes the worktree's own
/// git config ([`retry_takes_git_config`]), keeps for the run: the config
/// of `cwd`, the run's worktree (its link read from `repo_root`), as it is
/// now. Run off the UI thread.
fn current_git_config(repo_root: Option<&Path>, cwd: &Path) -> Result<String, String> {
    config_now(&GitLink::expect(repo_root, cwd)?)
}

/// Keep `state`, the worktree's own git config an owner's Retry of an
/// item took, as the record of its whole chain: `idea` and each of its
/// `items` still to run (a completed one runs nothing more).
fn accept_chain_git_config(idea: &mut Run, items: &mut [Run], state: &str) {
    idea.git_config = Some(state.to_string());
    for item in items.iter_mut().filter(|r| r.state != RunState::Completed) {
        item.git_config = Some(state.to_string());
    }
}

/// Run `read` (git or gh through a runner that checks `link`) between two
/// [`GitLink::check`]s. `Err` with the link's note when the worktree's
/// link or own git config was wrong before it or is after it: a read whose
/// own failure is only noted would otherwise take a refused command for
/// that failure, and the run would not stop for it.
fn guard_read<T>(link: &GitLink, read: impl FnOnce() -> T) -> Result<T, String> {
    link.check()?;
    let out = read();
    link.check()?;
    Ok(out)
}

/// What one read of a CI watch's PR gave: `Err` with the note the run
/// stops with when the worktree's link or own git config refused it.
type PollRead = Result<Result<Option<forge::HeadChecks>, forge::ForgeError>, String>;

/// One poll of a CI watch: PR `url`'s head and checks, read with gh
/// through `runner` (which checks `link`), in `cwd`.
fn ci_poll_read<R: forge::CommandRunner>(link: &GitLink, runner: R, cwd: &Path, url: &str) -> PollRead {
    guard_read(link, || GhCli::with_runner(runner).pr_head_checks(cwd, url))
}

/// What a poll's `answer` means ([`ci_read`]; `None`: no answer in time):
/// a read the link refused stops the run with its note.
fn ci_poll_decision(
    answer: Option<PollRead>,
    pushed: &str,
    since_push: std::time::Duration,
    has_workflows: bool,
) -> (CiDecision, Vec<forge::CheckDetail>) {
    match answer {
        Some(Err(note)) => (CiDecision::Stop(note), Vec::new()),
        Some(Ok(read)) => ci_read(Some(read), pushed, since_push, has_workflows),
        None => ci_read(None, pushed, since_push, has_workflows),
    }
}

/// A red watch's `ci-failures.md` text for its `failed` checks, their logs
/// read with gh through `runner` (which checks `link`), in `cwd`. `Err`
/// with the note the run stops with when the link refused them.
fn ci_poll_failures<R: forge::CommandRunner>(
    link: &GitLink,
    runner: R,
    cwd: &Path,
    failed: &[forge::CheckDetail],
) -> Result<String, String> {
    guard_read(link, || {
        let forge = GhCli::with_runner(runner);
        ci_failures_text(failed, |id| forge.failed_log(cwd, id))
    })
}

/// What a `deliver` stage reads before it decides: the worktree's commit,
/// the branch's change (`None`: not read) and whether the open PR changes
/// CI workflows (`None`: no PR, or not read).
type DeliverReads = (Result<String, String>, Option<Result<String, String>>, Option<bool>);

/// [`DeliverReads`] for `cwd`, with git and gh through `runner` (which
/// checks `link`): the branch's change only when the run `verifies`
/// (against the run's `base`), the PR's files only for an open `pr`. A read
/// that fails is noted as such; `Err` with the note the run stops with
/// when the link refused one.
fn deliver_reads<R: worktrees::CommandRunner + forge::CommandRunner + Clone>(
    link: &GitLink,
    runner: &R,
    cwd: &Path,
    verifies: bool,
    base: Option<&str>,
    pr: Option<&str>,
) -> Result<DeliverReads, String> {
    let head = guard_read(link, || head_commit(runner, cwd))?;
    let change = match verifies {
        true => Some(guard_read(link, || branch_change(runner, cwd, base))?),
        false => None,
    };
    // What the PR changes, as GitHub has it: `None` when it could not be
    // read.
    let workflows = match pr {
        Some(url) => guard_read(link, || GhCli::with_runner(runner.clone()).pr_changed_files(cwd, url))?
            .inspect_err(|e| log::warn!("factory deliver: {e}"))
            .ok()
            .map(|files| touches_workflows(&files)),
        None => None,
    };
    Ok((head, change, workflows))
}

/// Runs the handoff's git and gh with git's terminal prompts off, so a push
/// that needs credentials fails instead of waiting on a prompt in no window.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoPromptRunner;

#[cfg(test)]
impl NoPromptRunner {
    fn output(cwd: Option<&Path>, program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
        let mut cmd = os_compat::process::command(program);
        cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.output()
    }
}

#[cfg(test)]
impl worktrees::CommandRunner for NoPromptRunner {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<worktrees::CommandOutput> {
        let out = Self::output(cwd, program, args)?;
        Ok(worktrees::CommandOutput {
            status: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
impl forge::CommandRunner for NoPromptRunner {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<forge::CommandOutput> {
        let out = Self::output(cwd, program, args)?;
        Ok(forge::CommandOutput {
            status: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// The task member whose pane key is `member_key` (the one the run started on).
fn member_for_key<'a>(
    members: &'a [worktrees::TaskMember],
    member_key: &str,
) -> Option<&'a worktrees::TaskMember> {
    let (_, worktree_id) = a2a_broker::parse_task_member_pane_key(member_key)?;
    members.iter().find(|m| m.worktree_id == worktree_id)
}

/// The handoff's PR request: `Ok(None)` for a run with nothing to open, and
/// an error when there is a PR to open but the member to push from is gone.
#[cfg(test)]
fn handoff_request(
    run: &Run,
    member: Option<&worktrees::TaskMember>,
) -> Result<Option<forge::CreatePrRequest>, String> {
    handoff_request_with(run, member, None)
}

/// [`handoff_request`], with a verified run's `proof` ([`pr_request_with`]).
fn handoff_request_with(
    run: &Run,
    member: Option<&worktrees::TaskMember>,
    proof: Option<&PrProof>,
) -> Result<Option<forge::CreatePrRequest>, String> {
    match member {
        Some(m) => Ok(pr_request_with(run, &run_branch(run, &m.branch), proof)),
        None if pr_request(run, "").is_some() => Err("the task's worktree is gone".to_string()),
        None => Ok(None),
    }
}

/// The latest Done triage attempt's outputs.
fn triage_outputs(run: &Run) -> Option<&BTreeMap<String, serde_json::Value>> {
    run.attempts
        .iter()
        .rev()
        .filter(|a| a.stage == "triage")
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => Some(outputs),
            _ => None,
        })
}

/// Triage's output `key` on one line, trimmed; `None` when blank.
fn triage_text(run: &Run, key: &str) -> Option<String> {
    let text = one_line(&::factory::value_text(triage_outputs(run)?.get(key)?));
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The triage stage's `answer`, when it gave one worth showing.
pub(crate) fn triage_answer(run: &Run) -> Option<String> {
    triage_text(run, "answer").filter(|a| !a.eq_ignore_ascii_case("none"))
}

/// The note a run that opened no PR ends with, for task `task`: what is
/// missing when triage found the request unclear, else triage's answer.
fn no_pr_note(run: &Run, task: &str) -> Option<String> {
    let unclear = triage_text(run, "goal").is_some_and(|g| g.eq_ignore_ascii_case("unclear"));
    if !unclear {
        return triage_answer(run);
    }
    Some(match triage_text(run, "complexity") {
        Some(missing) => format!("‘{task}’: the request is unclear: {missing}"),
        None => format!("‘{task}’: the request is unclear."),
    })
}

/// The app job foreman stage `stage` of `bp` does; `deliver` for a stage
/// that names none (or is unknown).
pub(crate) fn foreman_job(bp: &Blueprint, stage: &str) -> ForemanJob {
    bp.stage(stage)
        .and_then(|s| s.does)
        .unwrap_or(ForemanJob::Deliver)
}

/// What a `deliver` stage does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeliverPlan {
    /// Nothing to open (an answer-only or unclear request): report the answer.
    NoPr,
    /// The PR an `open_pr` stage opened passed CI: take it out of draft.
    MarkReady(String),
    /// The PR an `open_pr` stage opened did not pass CI on the branch's
    /// commit: leave it a draft, saying why (`note`).
    LeaveDraft { url: String, note: &'static str },
    /// No PR yet: push and open a draft (Request to PR's handoff).
    OpenDraft,
    /// The branch's change is not the one verify saw its UI change on
    /// (commits landed since, or either could not be read): verify again
    /// ([`::factory::Run::reverify`]). Only with an `open_pr` stage's PR,
    /// so never in Request to PR.
    Reverify,
    /// Leave the PR a draft and hold the run for the owner, for `reason`
    /// (one of the `HOLD_` reasons).
    Hold { url: String, reason: &'static str },
}

/// The note (and output) of a `deliver` that left the PR a draft.
const LEFT_A_DRAFT: &str = "left the PR as a draft: CI did not pass";
/// The same, when the latest review's verdict was not `pass`.
const LEFT_REVIEW_FAILED: &str = "left the PR as a draft: the review did not pass";
/// The same, when CI passed on an older commit than the branch's.
const LEFT_NEW_COMMITS: &str = "left the PR as a draft: new commits since CI passed";
/// The same, when the branch's commit could not be read.
const LEFT_UNREAD_HEAD: &str = "left the PR as a draft: could not read the branch's commit";
/// The same, when the files the PR changes could not be read from GitHub.
const LEFT_UNREAD_FILES: &str = "left the PR as a draft: could not read the files it changes";
/// The same, when the latest verify found the UI change broken (an agent
/// routed past the fix loop): a broken app is not a hold.
const LEFT_BROKEN: &str = "left the PR as a draft: verify found the change broken";

/// What an app stage records about the PR it left or opened: its `pr_url`
/// and whether it is `ready` for review or still a `draft`.
fn pr_outputs(url: Option<&str>, ready: bool) -> BTreeMap<String, serde_json::Value> {
    let mut outputs = BTreeMap::new();
    if let Some(url) = url {
        outputs.insert("pr_url".to_string(), serde_json::json!(url));
        outputs.insert("pr".to_string(), serde_json::json!(if ready { "ready" } else { "draft" }));
    }
    outputs
}

/// What a PR job that opened or found `done`'s PR records: [`pr_outputs`]
/// (a draft), and for a run that verified, how many proof files were
/// `attached` and the paths `not_attached` (with the `note` when the GitHub
/// CLI here can't attach, or the proof of an open PR could not be updated).
fn delivered_outputs(done: &Delivered) -> BTreeMap<String, serde_json::Value> {
    let mut outputs = pr_outputs(Some(done.url.as_str()), false);
    if let Some(p) = &done.proof {
        outputs.insert("attached".to_string(), serde_json::json!(p.attached));
        outputs.insert("not_attached".to_string(), serde_json::json!(p.not_attached));
        if let Some(note) = p.note() {
            outputs.insert("note".to_string(), serde_json::json!(note));
        }
    }
    outputs
}

/// The PR an `open_pr` stage of `run` opened: the `pr_url` of its latest
/// Done attempt. Read from the run, never looked up by branch (GitHub's
/// search misses a new PR for a while).
fn open_pr_url(run: &Run, bp: &Blueprint) -> Option<String> {
    run.attempts
        .iter()
        .rev()
        .filter(|a| foreman_job_of(bp, &a.stage) == Some(ForemanJob::OpenPr))
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => outputs
                .get("pr_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(String::from),
            _ => None,
        })
}

/// The job of `stage` when it is a foreman stage of `bp`.
fn foreman_job_of(bp: &Blueprint, stage: &str) -> Option<ForemanJob> {
    bp.stage(stage).and_then(|s| s.does)
}

/// The commit `run`'s latest `watch_ci` stage last passed CI on: the
/// `commit` of its latest Done attempt, when that one ended green. `None`
/// when it did not (or recorded no commit), or there was no watch.
fn last_green_commit(run: &Run, bp: &Blueprint) -> Option<Option<String>> {
    let outputs = last_watch_outputs(run, bp)?;
    (outputs.get("outcome").and_then(|v| v.as_str()) == Some("green")).then(|| {
        outputs
            .get("commit")
            .and_then(|v| v.as_str())
            .map(String::from)
    })
}

/// The outputs of the latest Done attempt of `run`'s latest `watch_ci`
/// stage.
fn last_watch_outputs<'a>(
    run: &'a Run,
    bp: &Blueprint,
) -> Option<&'a BTreeMap<String, serde_json::Value>> {
    let stage = &run
        .attempts
        .iter()
        .rev()
        .find(|a| foreman_job_of(bp, &a.stage) == Some(ForemanJob::WatchCi))?
        .stage;
    run.attempts
        .iter()
        .rev()
        .filter(|a| &a.stage == stage)
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => Some(outputs),
            _ => None,
        })
}

/// Whether `run`'s latest CI watch ended green because CI could not run on
/// its stacked PR (see [`CiDecision::NoCiStacked`]).
fn watch_no_ci_stacked(run: &Run, bp: &Blueprint) -> bool {
    last_watch_outputs(run, bp)
        .and_then(|o| o.get("no_ci_stacked"))
        .is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"))
}

/// Whether `run`'s latest review passed: the `verdict` of the latest Done
/// attempt (of any stage) that gave one is `pass`. A run with no review at
/// all is not held back by it.
fn review_passed(run: &Run) -> bool {
    latest_outputs_with(run, &["verdict"])
        .and_then(|o| o.get("verdict"))
        .is_none_or(|v| {
            ::factory::value_text(v)
                .trim()
                .eq_ignore_ascii_case("pass")
        })
}

/// What `run`'s `deliver` stage does: nothing to open, mark the open PR
/// ready (only after a passed review, if there was one, and a green watch
/// on `head`, the worktree's commit now: `None` when it could not be
/// read; then held when the PR changes CI `workflows`
/// ([`::factory::HOLD_WORKFLOWS`]; `None`, not read, leaves it a draft);
/// then the hold rule, [`hold_plan`], with `change`, the branch's
/// change id now: [`change_id`]), verify again, hold the run, leave it a
/// draft, or open a draft. A stacked item CI could not run on is left a
/// draft, or held when the hold rule (without re-verifying) says so.
pub(crate) fn deliver_plan(
    run: &Run,
    bp: &Blueprint,
    head: Option<&str>,
    change: Option<&str>,
    workflows: Option<bool>,
) -> DeliverPlan {
    if pr_request(run, "").is_none() {
        return DeliverPlan::NoPr;
    }
    let Some(url) = open_pr_url(run, bp) else {
        return DeliverPlan::OpenDraft;
    };
    if !review_passed(run) {
        return DeliverPlan::LeaveDraft {
            url,
            note: LEFT_REVIEW_FAILED,
        };
    }
    // Green only because CI could not run on the stacked PR: never ready,
    // but a risky or unproven item is flagged too (with no CI, nothing
    // re-verifies it).
    if watch_no_ci_stacked(run, bp) {
        return hold_plan(run, bp, &url, change, false).unwrap_or(DeliverPlan::LeaveDraft {
            url,
            note: NO_CI_STACKED_NOTE,
        });
    }
    // The hold rule only once CI passed on the branch's commit.
    let note = match (last_green_commit(run, bp), head) {
        (None, _) => LEFT_A_DRAFT,
        (Some(_), None) => LEFT_UNREAD_HEAD,
        (Some(Some(green)), Some(head)) if green == head => {
            return match workflows {
                Some(false) => hold_plan(run, bp, &url, change, true).unwrap_or(DeliverPlan::MarkReady(url)),
                // The branch changes what CI checks: only the owner takes it
                // out of draft.
                Some(true) => DeliverPlan::Hold {
                    url,
                    reason: ::factory::HOLD_WORKFLOWS,
                },
                None => DeliverPlan::LeaveDraft {
                    url,
                    note: LEFT_UNREAD_FILES,
                },
            };
        }
        (Some(_), Some(_)) => LEFT_NEW_COMMITS,
    };
    DeliverPlan::LeaveDraft { url, note }
}

/// Verify `run` again from its handoff ([`::factory::Run::reverify`]), or
/// when it can't (verify at its round cap, or too few attempts left for
/// the lap), the reason to hold it: [`::factory::HOLD_CHANGED`].
fn reverify_or_hold(run: &mut Run, bp: &Blueprint, now: &str) -> Result<Step, &'static str> {
    run.reverify(bp, now).ok_or(::factory::HOLD_CHANGED)
}

/// Hold `run` at its handoff for `reason` ([`::factory::Run::hold`]), the
/// handoff attempt first recording the PR `url` it left a draft (as any
/// handoff that leaves one does) and the reason as its note, so neither
/// is lost.
fn hold_at_handoff(run: &mut Run, url: &str, reason: &str, now: &str) -> Step {
    let running = matches!(run.state, RunState::Running { .. });
    if let Some(cur) = run.current_mut().filter(|_| running)
        && cur.result.is_none()
    {
        let mut outputs = pr_outputs(Some(url).filter(|u| !u.is_empty()), false);
        outputs.insert("note".to_string(), serde_json::json!(reason));
        cur.result = Some(::factory::StageResult::Done {
            next: Some(::factory::END.to_string()),
            outputs,
        });
    }
    run.hold(reason, now)
}

/// The latest Done attempt of `bp`'s verify stage in `run`.
fn latest_verify<'a>(run: &'a Run, bp: &Blueprint) -> Option<&'a ::factory::StageAttempt> {
    let stage = bp.verify_stage()?;
    run.attempts
        .iter()
        .rev()
        .filter(|a| a.stage == stage)
        .find(|a| matches!(a.result, Some(::factory::StageResult::Done { .. })))
}

/// How many proof files reached the PR: the `attached` count of `run`'s
/// latest Done `open_pr` attempt (a number, or text holding one); 0 when it
/// recorded none.
fn proof_attached(run: &Run, bp: &Blueprint) -> u64 {
    run.attempts
        .iter()
        .rev()
        .filter(|a| foreman_job_of(bp, &a.stage) == Some(ForemanJob::OpenPr))
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => Some(outputs.get("attached").map(|v| {
                v.as_u64()
                    .or_else(|| ::factory::value_text(v).trim().parse().ok())
                    .unwrap_or(0)
            })),
            _ => None,
        })
        .flatten()
        .unwrap_or(0)
}

/// The hold rule at the handoff of `run`'s open PR `url`, for a workflow
/// with a verify stage (`None`, never holding, for one without): from the
/// latest verify's outcome (a run that never verified reads as an unclear
/// one, so it is verified), in this order:
///
/// - a UI change verified on another change than `change` (the branch's
///   now; `None`, or no change recorded at verify, counts as changed):
///   with `reverify`, [`DeliverPlan::Reverify`]; without (a stacked item
///   CI could not run on, which nothing verifies again),
///   [`::factory::HOLD_CHANGED`];
/// - a risk that is not low or medium (an unknown one too):
///   [`::factory::HOLD_RISK_HIGH`];
/// - for a UI change: an app that could not run
///   ([`::factory::HOLD_COULD_NOT_RUN`]); a broken one is left a draft,
///   not held; no proof listed ([`::factory::HOLD_NO_PROOF`]); none of it
///   attached to the PR ([`::factory::HOLD_NOT_ATTACHED`]).
///
/// `None` when nothing holds the PR back.
fn hold_plan(
    run: &Run,
    bp: &Blueprint,
    url: &str,
    change: Option<&str>,
    reverify: bool,
) -> Option<DeliverPlan> {
    bp.verify_stage()?;
    let latest = latest_verify(run, bp);
    let outcome = match latest.and_then(|a| a.result.as_ref()) {
        Some(::factory::StageResult::Done { outputs, .. }) => ::factory::verify_outcome(outputs),
        _ => ::factory::verify_outcome(&BTreeMap::new()),
    };
    let verified = latest.and_then(|a| a.verified_change.as_deref());
    let hold = |reason| {
        Some(DeliverPlan::Hold {
            url: url.to_string(),
            reason,
        })
    };
    if outcome.ui_change && (change.is_none() || change != verified) {
        if reverify {
            return Some(DeliverPlan::Reverify);
        }
        return hold(::factory::HOLD_CHANGED);
    }
    if !matches!(outcome.risk, Some(::factory::Risk::Low | ::factory::Risk::Medium)) {
        return hold(::factory::HOLD_RISK_HIGH);
    }
    if !outcome.ui_change {
        return None;
    }
    match outcome.works {
        ::factory::Works::CouldNotRun => return hold(::factory::HOLD_COULD_NOT_RUN),
        ::factory::Works::Broken => {
            return Some(DeliverPlan::LeaveDraft {
                url: url.to_string(),
                note: LEFT_BROKEN,
            });
        }
        ::factory::Works::Works => {}
    }
    if outcome.proof.is_empty() {
        return hold(::factory::HOLD_NO_PROOF);
    }
    if proof_attached(run, bp) == 0 {
        return hold(::factory::HOLD_NOT_ATTACHED);
    }
    None
}

/// The note a held run's handoff records when you take its PR out of draft.
pub(crate) const MARKED_READY_NOTE: &str = "marked ready by you";

/// A held item's **Retry** tooltip while another run of its idea builds
/// (the manual Push refusal's wording, ruling R14, for Retry).
pub(crate) const HELD_RETRY_TIP: &str = "A run of this idea is building; Retry once it stops";

/// Why held run `run`'s **Retry** waits: it is an item, and another item of
/// its idea among `runs` is building (running, queued, awaiting approval,
/// waiting on you or on a usage limit), so verifying again would switch
/// the shared worktree under it. A failed, stopped or held-back item is not
/// building. `None` when it may retry.
pub(crate) fn held_retry_blocked(runs: &[&Run], run: &Run) -> Option<&'static str> {
    let idea = run.parent.as_deref()?;
    runs.iter()
        .any(|r| {
            r.id != run.id
                && r.parent.as_deref() == Some(idea)
                && matches!(
                    r.state,
                    RunState::Running { .. }
                        | RunState::Queued { .. }
                        | RunState::AwaitingApproval { .. }
                        | RunState::NeedsYou { .. }
                        | RunState::Limited { .. }
                )
        })
        .then_some(HELD_RETRY_TIP)
}

/// **Mark ready** took held run `run`'s PR out of draft: the app stage that
/// recorded the PR (its handoff) now records it `ready`, with
/// [`MARKED_READY_NOTE`], and the hold is cleared. `false`, changing
/// nothing, unless `run` is completed and held.
pub(crate) fn mark_held_ready(run: &mut Run, bp: &Blueprint) -> bool {
    if run.state != RunState::Completed || run.held.is_none() {
        return false;
    }
    let recorded = run
        .attempts
        .iter_mut()
        .rev()
        .filter(|a| bp.stage(&a.stage).is_some_and(|s| bp.is_foreman(s)))
        .find_map(|a| match &mut a.result {
            Some(::factory::StageResult::Done { outputs, .. }) if outputs.contains_key("pr") => Some(outputs),
            _ => None,
        });
    if let Some(outputs) = recorded {
        outputs.insert("pr".to_string(), serde_json::json!("ready"));
        outputs.insert("note".to_string(), serde_json::json!(MARKED_READY_NOTE));
    }
    run.release_hold();
    true
}

/// A proof file as the verify stage's record shows it: its caption, the
/// file in the worktree when it may be shown and opened (`None` for one
/// that is gone, or one a later verify may have replaced), and whether it
/// is a video (shown by its caption, with no thumbnail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownProof {
    pub(crate) caption: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) video: bool,
}

/// The proof files of `outcome` in worktree `cwd` that the record shows, in
/// the order listed: those that pass [`checked_proof`] (inside
/// `.harness/proof/`, an image or video) with their file, so a click never
/// opens anything else an agent listed, and those whose file is gone (a
/// later verify in the worktree cleared the folder) by their caption alone.
/// `current`: no later verify ran in the worktree, so its files are this
/// verify's; otherwise every one shows by its caption alone.
pub(crate) fn shown_proof(cwd: &Path, outcome: &::factory::VerifyOutcome, current: bool) -> Vec<ShownProof> {
    let (items, rejected) = checked_proof(cwd, outcome);
    let is_video = |path: &Path| {
        path.extension()
            .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
    };
    let mut shown = Vec::new();
    for proof in &outcome.proof {
        let listed = one_line(proof.path.trim());
        // Each path once, whether its file is there or gone.
        if shown.iter().any(|s: &(String, ShownProof)| s.0 == listed) {
            continue;
        }
        if let Some(item) = items.iter().find(|i| i.listed == listed) {
            shown.push((
                listed,
                ShownProof {
                    caption: item.caption.clone(),
                    path: current.then(|| cwd.join(&item.file.path)),
                    video: is_video(&item.file.path),
                },
            ));
        } else if rejected.iter().any(|(l, why)| *l == listed && why == "missing") {
            let caption = capped(one_line(proof.caption.trim()).trim(), MAX_CAPTION);
            shown.push((
                listed.clone(),
                ShownProof {
                    caption: if caption.is_empty() { listed.clone() } else { caption },
                    path: None,
                    video: is_video(Path::new(&listed)),
                },
            ));
        }
    }
    shown.into_iter().map(|(_, p)| p).collect()
}

/// Whether verify attempt `index` of `run` was the last verify to start in
/// its worktree: no verify attempt (stage `stage`) of `runs` (its task's)
/// started after it, so the files in `.harness/proof/` are still its own.
/// Stamps that do not read count as later.
pub(crate) fn proof_is_current(runs: &[&Run], run: &Run, index: usize, stage: &str) -> bool {
    let Some(at) = run.attempts.get(index).and_then(|a| a.started_at.trim().parse::<u64>().ok()) else {
        return false;
    };
    runs.iter().all(|r| {
        r.attempts.iter().enumerate().all(|(i, a)| {
            a.stage != stage
                || (r.id == run.id && i == index)
                || a.started_at.trim().parse::<u64>().is_ok_and(|t| t <= at && !(r.id == run.id && i > index))
        })
    })
}

/// The verification skill a verify record links to: the repo's own in
/// worktree `cwd`, else the one kept for repo `key` in `store`, with
/// whether it is that kept one (which **Discard skill** applies to).
/// `None` when there is neither (no run has saved one yet).
pub(crate) fn record_skill(cwd: &Path, store: &Path, key: Option<&str>) -> Option<(PathBuf, bool)> {
    if let Some(path) = ::factory::repo_skill(cwd) {
        return Some((path, false));
    }
    ::factory::kept_skill(store, key?).map(|kept| (kept.path, true))
}

/// The gotchas the app added to the kept skill after verify `attempt`
/// finished: its `gotchas_added` output ([`record_after_verify`]), a JSON
/// list, or text holding one. Empty when it has none.
pub(crate) fn gotchas_added(attempt: &::factory::StageAttempt) -> Vec<String> {
    let Some(::factory::StageResult::Done { outputs, .. }) = &attempt.result else {
        return Vec::new();
    };
    let list = match outputs.get("gotchas_added") {
        Some(serde_json::Value::Array(list)) => list.clone(),
        Some(serde_json::Value::String(text)) => serde_json::from_str(text).unwrap_or_default(),
        _ => Vec::new(),
    };
    list.iter()
        .filter_map(|g| g.as_str())
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
        .collect()
}

/// `<data_dir>/factory/deleted`: where a discarded kept skill goes, to be
/// restored by hand.
pub(crate) fn skill_deleted_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("factory").join("deleted")
}

/// Whether `run` is running a `watch_ci` stage of `bp`.
fn watching_ci(run: &Run, bp: &Blueprint) -> bool {
    match &run.state {
        RunState::Running { stage } => foreman_job_of(bp, stage) == Some(ForemanJob::WatchCi),
        _ => false,
    }
}

/// Whether a run read from disk was cut short: a stage that never got its
/// tab (the app quit in between), or a foreman stage, which nothing would
/// finish. A `watch_ci` stage is not: the app resumes watching it.
fn interrupted_on_load(run: &Run, bp: &Blueprint) -> bool {
    matches!(run.state, RunState::Running { .. })
        && run.current().is_none_or(|a| a.tab_id.is_none())
        && !watching_ci(run, bp)
}

/// Whether `run` is in a `watch_ci` stage with no watcher on its current
/// attempt (`watching`: the attempt count a watcher serves), as after a
/// reload: the tick starts one. Not while the item's branch is being
/// prepared for that attempt (`preparing`): the launch after it starts the
/// watcher, and a second one would push and poll beside it.
fn needs_ci_watcher(
    run: &Run,
    bp: &Blueprint,
    watching: Option<usize>,
    preparing: Option<usize>,
) -> bool {
    let attempts = Some(run.attempts.len());
    watching_ci(run, bp) && watching != attempts && preparing != attempts
}

impl HarnessWorkspace {
    /// Start a factory run of the listed workflow named `workflow` on
    /// `task_id`, for `request`, with `approvals` marking stages that pause
    /// for approval in this run. The workflow is saved with the run, which
    /// follows that copy from then on. Refused, with a note and nothing
    /// created, for a task the factory cannot run, or a workflow stage
    /// whose agent it cannot start.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_factory_run(
        &mut self,
        task_id: &str,
        request: &str,
        workflow: &str,
        approvals: BTreeMap<String, bool>,
        review_agent: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self.task_store.get(task_id).cloned() else {
            self.set_error_note(format!("No task {task_id} to run the factory on."));
            cx.notify();
            return;
        };
        let Some(blueprint) = self
            .factory
            .workflows
            .iter()
            .find(|w| w.name == workflow)
            .map(|w| with_review_agent(w, &task.agent_kind, review_agent))
        else {
            self.set_error_note(format!(
                "‘{}’: {}",
                task.name,
                unlisted_workflow_note(workflow)
            ));
            cx.notify();
            return;
        };
        let agent = agent_display(&task.agent_kind);
        let refusal = if task.members.len() != 1 {
            Some(format!(
                "‘{}’ spans {} projects; the factory runs single-project tasks only.",
                task.name,
                task.members.len()
            ))
        } else if !factory_supported(&task.agent_kind) {
            Some(unsupported_task_agent_note(&agent))
        } else if self.has_command_override(&task.agent_kind) {
            Some(format!(
                "The factory cannot run {agent} with a custom launch command (Settings → Agents)."
            ))
        } else if self
            .factory
            .runs
            .values()
            .any(|l| l.run.task_id == task.id && l.run.is_active())
        {
            Some(format!("‘{}’ already has a factory run.", task.name))
        } else {
            let program = agent_runtime::default_invocation(&task.agent_kind).0;
            agent_runtime::resolve_on_path(program).is_none().then(|| {
                format!("`{program}` is not on PATH, so the factory cannot start {agent}.")
            })
        };
        // A backstop: New Task checks the workflow before it creates the
        // task.
        let refusal = refusal.or_else(|| {
            workflow_refusal(&blueprint, &task.agent_kind, &agent_on_path, &|kind| {
                self.has_command_override(kind)
            })
        });
        if let Some(refusal) = refusal {
            self.set_error_note(refusal);
            cx.notify();
            return;
        }
        let member = &task.members[0];
        let now = super::now_stamp();
        let mut id = new_run_id(&now);
        let mut n = 2;
        while self.factory.runs.contains_key(&id) {
            id = format!("{}-{n}", new_run_id(&now));
            n += 1;
        }
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &task.slug);
        let lease = match lease_run(&runs_dir, &id) {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                self.set_error_note(format!(
                    "‘{}’: another openOrchestra instance holds factory run {id}.",
                    task.name
                ));
                cx.notify();
                return;
            }
            Err(e) => {
                self.set_error_note(format!(
                    "‘{}’: could not start a factory run ({e}).",
                    task.name
                ));
                cx.notify();
                return;
            }
        };
        if let Err(e) = ::factory::save_blueprint_snapshot(&runs_dir, &id, &blueprint) {
            self.set_error_note(format!(
                "‘{}’: could not start a factory run ({e}).",
                task.name
            ));
            cx.notify();
            return;
        }
        // The images as their copies in the worktree, which every stage's
        // agent gets (see `AgentLaunchPrep::resolve`).
        let request = factory_request(
            request,
            &worktrees::worktree_attachment_paths(&worktrees::read_task_attachments(
                &self.data_dir.join("tasks"),
                &task.slug,
            )),
        );
        // The plan's approval is locked on, whatever the ticks said.
        let mut approvals = approvals;
        lock_split_approvals(&blueprint, &mut approvals);
        let (run, step) = Run::start(&id, &task.id, &request, &blueprint, approvals, &now);
        self.factory.runs.insert(
            id.clone(),
            LiveRun {
                run,
                blueprint,
                blueprint_broken: false,
                task_slug: task.slug.clone(),
                cwd: member.path.clone(),
                member_key: a2a_broker::task_member_pane_key(&task.id, &member.worktree_id),
                probe: ResultProbe::new(),
                idle_since: None,
                launched_at: None,
                seen_record: false,
                reloaded: false,
                lease: Some(lease),
                typing_answer: None,
                ended_at: None,
                ci_watch: None,
                watching: None,
                preparing: None,
                watch: ScreenWatch::default(),
                limit: LimitWait::default(),
                resend: None,
                skills: None,
            },
        );
        // The task's live pane set shows the run in its Factory tab. New
        // Task (the only caller) has just selected the new task, so its set
        // is live on a Shell: it opens on the run instead.
        self.ensure_factory_tab(&task.id, cx);
        let member_key = a2a_broker::task_member_pane_key(&task.id, &member.worktree_id);
        self.show_factory_tab(&member_key, window, cx);
        // New Task starts on this workflow next time.
        self.prefs.factory_workflow = Some(workflow.to_string());
        self.save_prefs(cx);
        self.save_factory_run(&id, cx);
        self.factory_record_then_start(&id, step, window, cx);
        // Without gh the run can still do its work, but not open its PR:
        // say so now rather than at the handoff. `gh --version` blocks.
        let name = task.name.clone();
        cx.spawn(async move |view, cx| {
            let gh = cx.background_spawn(async { GhCli::new().available() }).await;
            if !gh {
                let _ = view.update(cx, |ws, cx| {
                    ws.set_note(format!(
                        "‘{name}’: the GitHub CLI (gh) is not installed or not signed in, so the factory run cannot open its draft PR at the end."
                    ));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Tell the user about each run [`FactoryState::load`] parked as
    /// interrupted, as a live stall would: a note and an alert. Called
    /// once, when the workspace is built.
    pub(crate) fn factory_announce_load_stalls(&mut self, cx: &mut App) {
        for run_id in std::mem::take(&mut self.factory.parked_on_load) {
            self.factory_parked(&run_id, cx);
        }
    }

    /// Whether this instance drives run `run_id` (holds its lease).
    pub(crate) fn factory_run_held(&self, run_id: &str) -> bool {
        self.factory.runs.get(run_id).is_some_and(LiveRun::held)
    }

    /// Whether this instance holds the lease on run `run_id`, which it has
    /// loaded; `None` when it has not loaded it.
    pub(crate) fn factory_run_lease(&self, run_id: &str) -> Option<bool> {
        self.factory.runs.get(run_id).map(LiveRun::held)
    }

    /// Whether run `run_id` is loaded in this session, held or not. A run
    /// that is not can still be acted on: the action loads it.
    pub(crate) fn factory_run_loaded(&self, run_id: &str) -> bool {
        self.factory.runs.contains_key(run_id)
    }

    /// The runs this instance has loaded, by id.
    pub(crate) fn factory_loaded_run_ids(&self) -> std::collections::HashSet<String> {
        self.factory.runs.keys().cloned().collect()
    }

    /// The worktree run `run_id` works in, when this instance has loaded it.
    pub(crate) fn factory_run_cwd(&self, run_id: &str) -> Option<PathBuf> {
        self.factory.runs.get(run_id).map(|l| l.cwd.clone())
    }

    /// The worktree each run this instance has loaded works in, by run id.
    pub(crate) fn factory_loaded_run_cwds(&self) -> HashMap<String, PathBuf> {
        self.factory
            .runs
            .iter()
            .map(|(id, l)| (id.clone(), l.cwd.clone()))
            .collect()
    }

    /// The workflow loaded run `run_id` follows; `None` when it is not
    /// loaded or its saved workflow could not be read.
    pub(crate) fn factory_run_blueprint(&self, run_id: &str) -> Option<&Blueprint> {
        self.factory
            .runs
            .get(run_id)
            .filter(|l| !l.blueprint_broken)
            .map(|l| &l.blueprint)
    }

    /// The newest run of `task_id` this session knows about.
    pub(crate) fn factory_run_for_task(&self, task_id: &str) -> Option<&Run> {
        let id = self.factory_newest_run_id(task_id)?;
        self.factory.runs.get(&id).map(|l| &l.run)
    }

    /// The stage chips of `task_id`'s newest run (see
    /// [`factory_board::chip_marks`]), while that run is not completed. None
    /// for a run whose saved workflow could not be read.
    pub(crate) fn factory_task_chips(
        &self,
        task_id: &str,
    ) -> Vec<(String, factory_board::StageMark)> {
        let Some(live) = self
            .factory_newest_run_id(task_id)
            .and_then(|id| self.factory.runs.get(&id))
        else {
            return Vec::new();
        };
        if live.blueprint_broken || live.run.state == RunState::Completed {
            return Vec::new();
        }
        factory_board::chip_marks(&live.blueprint, &live.run)
    }

    /// Whether any run this instance shows is running a stage: a task row's
    /// RUNNING pill may be spinning.
    pub(crate) fn factory_any_running(&self) -> bool {
        self.factory.runs.values().any(|l| shows_running(&l.run))
    }

    /// Whether `task_id`'s newest run is running a stage ([`shows_running`]):
    /// its row says RUNNING while it does.
    pub(crate) fn factory_task_running(&self, task_id: &str) -> bool {
        self.factory_newest_run_id(task_id)
            .and_then(|id| self.factory.runs.get(&id))
            .is_some_and(|l| shows_running(&l.run))
    }

    /// Whether `task_id`'s newest run waits out its agent's usage limit.
    pub(crate) fn factory_task_limited(&self, task_id: &str) -> bool {
        self.factory_newest_run_id(task_id)
            .and_then(|id| self.factory.runs.get(&id))
            .is_some_and(|l| matches!(l.run.state, RunState::Limited { .. }))
    }

    /// For a task whose newest run is an item of a split idea: its number
    /// and how many items the idea has, as this session knows them.
    pub(crate) fn factory_task_item(&self, task_id: &str) -> Option<(u32, u32)> {
        let run = &self.factory.runs.get(&self.factory_newest_run_id(task_id)?)?.run;
        let (k, idea) = (run.item?, run.parent.as_deref()?);
        let items = self
            .factory
            .runs
            .values()
            .filter(|l| l.run.parent.as_deref() == Some(idea))
            .count() as u32;
        Some((k, items.max(k)))
    }

    /// The id of the newest run of `task_id` this session knows about.
    /// For a split idea, the item it is on ([`chain_current`]).
    pub(crate) fn factory_newest_run_id(&self, task_id: &str) -> Option<String> {
        newest_run_id(self.factory.runs.values().map(|l| &l.run), task_id)
    }

    /// Make run `run_id` of `task_id` live in this session: already loaded,
    /// or read from disk (with its snapshot) and its lease taken, the way
    /// startup does, with the rest of its chain (its idea and every item),
    /// so the chain rules see all of it. `false` when it is missing, another
    /// instance holds its lease, or a run of the task outside its chain is
    /// active (each of the last two with a note saying so: every caller is
    /// an action the owner just took).
    pub(crate) fn factory_load_run(&mut self, run_id: &str, task_id: &str) -> bool {
        if self.factory.runs.contains_key(run_id) {
            return true;
        }
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return false;
        };
        let Some(member) = task.members.first().filter(|_| task.members.len() == 1) else {
            return false;
        };
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &task.slug);
        let on_disk = ::factory::load_runs(&runs_dir);
        let Some(run) = on_disk
            .iter()
            .find(|r| r.id == run_id && r.task_id == task_id)
            .cloned()
        else {
            return false;
        };
        if !chain_member_kept(&run, &on_disk) {
            return false;
        }
        let root = chain_root(&run).to_string();
        if other_chain_active(self.factory.runs.values().map(|l| &l.run), task_id, &root) {
            self.set_error_note(format!("‘{}’: {ANOTHER_RUN_ACTIVE_NOTE}", task.name));
            return false;
        }
        let lease = match lease_run(&runs_dir, run_id) {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                self.set_error_note(format!(
                    "‘{}’: another openOrchestra instance is running this run.",
                    task.name
                ));
                return false;
            }
            Err(e) => {
                log::warn!("could not take the lease on factory run {run_id}: {e}");
                return false;
            }
        };
        // Loaded for an action the user just took on it: no parked note.
        let now = super::now_stamp();
        let rest: Vec<Run> = on_disk
            .iter()
            .filter(|r| r.id != run_id && chain_root(r) == root)
            .filter(|r| !self.factory.runs.contains_key(&r.id))
            .filter(|r| chain_member_kept(r, &on_disk))
            .cloned()
            .collect();
        adopt_chain(
            &mut self.factory.runs,
            &self.factory.workflows,
            &runs_dir,
            &task.slug,
            &member.path,
            &member.worktree_id,
            (run, lease),
            rest,
            &now,
        );
        true
    }

    /// Read the runs this instance shows but another instance drives again
    /// from disk, off the UI thread, at most every [`UNHELD_REFRESH`] and
    /// one read at a time, so the sidebar row, its progress and the run bar
    /// follow the holder whether or not the Factory view is open. Nothing
    /// starts while this instance holds every run it has loaded.
    fn factory_refresh_unheld(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if !unheld_refresh_due(self.factory.unheld_reading, self.factory.unheld_read_at, now) {
            return;
        }
        let Some(req) = unheld_request(&self.factory.runs, &self.data_dir.join("tasks"), self.has_tmux)
        else {
            return;
        };
        self.factory.unheld_reading = true;
        self.factory.unheld_read_at = Some(now);
        cx.spawn(async move |view, cx| {
            let read = cx.background_spawn(async move { read_unheld(req) }).await;
            let _ = view.update(cx, |ws, cx| ws.factory_unheld_read(read, cx));
        })
        .detach();
    }

    /// A read of the runs another instance drives landed: each shows its
    /// copy on disk, and one whose holder let go is taken over. This
    /// instance alerts, notes and saves nothing for what it only read.
    fn factory_unheld_read(&mut self, read: UnheldRead, cx: &mut Context<Self>) {
        self.factory.unheld_reading = false;
        let tasks_root = self.data_dir.join("tasks");
        let applied = apply_unheld_read(&mut self.factory.runs, &tasks_root, read);
        for cwd in &applied.cwds {
            self.refresh_agent_status(cwd);
        }
        let ready = takeover_ready(&self.factory.runs, &applied, |key, tab| {
            self.factory_tab_open(key, tab)
        });
        for run_id in &ready {
            self.factory_take_over(run_id, cx);
        }
        if applied.changed {
            cx.notify();
        }
    }

    /// Drive run `run_id`, which this instance shows while another instance
    /// held it, now that its lease is free ([`take_over_chain`]): as a
    /// restart would have, with each run parked as interrupted announced.
    /// Not for a run whose task is archived or gone here, which a restart
    /// would not load either.
    fn factory_take_over(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(task_id) = self
            .factory
            .runs
            .get(run_id)
            .filter(|l| !l.held())
            .map(|l| l.run.task_id.clone())
        else {
            return;
        };
        let Some(task) = self
            .task_store
            .get(&task_id)
            .filter(|t| takes_over(Some(t)))
            .cloned()
        else {
            return;
        };
        // The holder may have archived or removed the task before it quit,
        // and this window's task list is older than its: tasks.json says.
        match worktrees::TaskStore::load(self.data_dir.join("tasks.json")) {
            Ok(store) if takes_over(store.get(&task_id)) => {}
            Ok(_) => return,
            Err(e) => {
                log::warn!("factory run {run_id}: tasks could not be read ({e}); not taken over");
                return;
            }
        }
        let member = &task.members[0];
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &task.slug);
        let Some(parked) = take_over_chain(
            &mut self.factory.runs,
            &self.factory.workflows,
            &runs_dir,
            &task.slug,
            &member.path,
            &member.worktree_id,
            run_id,
            &super::now_stamp(),
        ) else {
            return;
        };
        log::info!("factory run {run_id}: its holder let go of it, so this instance drives it now");
        for id in parked {
            self.factory_parked(&id, cx);
        }
        self.refresh_agent_status(&member.path);
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// Whether an action may move run `run_id` on: it is live in this
    /// session, and its saved workflow is readable. A run with a broken one
    /// is refused with a note, since it may only follow its own workflow.
    fn factory_actionable(&mut self, run_id: &str, cx: &mut Context<Self>) -> bool {
        if !self.factory_ensure_run(run_id) {
            // Loading may have left a note on why.
            cx.notify();
            return false;
        }
        // A Restack is switching the task's worktree between branches:
        // nothing may wake an agent or start a job there meanwhile.
        if self
            .factory
            .restacking
            .contains(&self.factory.runs[run_id].run.task_id)
        {
            let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
            self.set_error_note(format!("‘{task}’: {RESTACKING_NOTE}"));
            cx.notify();
            return false;
        }
        if !self.factory.runs[run_id].blueprint_broken {
            return true;
        }
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        self.set_error_note(broken_workflow_note(&task));
        cx.notify();
        false
    }

    /// [`Self::factory_load_run`] for a run whose task is not known: the
    /// task is the one whose run folder holds `run_id`.
    fn factory_ensure_run(&mut self, run_id: &str) -> bool {
        if self.factory.runs.contains_key(run_id) {
            return true;
        }
        let tasks_root = self.data_dir.join("tasks");
        let task_id = self
            .task_store
            .tasks()
            .iter()
            .find(|t| {
                ::factory::runs_dir(&tasks_root, &t.slug)
                    .join(run_id)
                    .join("run.json")
                    .exists()
            })
            .map(|t| t.id.clone());
        task_id.is_some_and(|task_id| self.factory_load_run(run_id, &task_id))
    }

    /// Approve the stage run `run_id` is waiting on. `true` when it was
    /// approved; `false` when the run could not be acted on here or was not
    /// waiting for approval.
    pub(crate) fn factory_approve(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return false;
        };
        let step = live.run.approve(&live.blueprint, &now);
        let taken = step != Step::Park;
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
        taken
    }

    /// Build the plan idea `run_id` is waiting on as one pull request: the
    /// idea goes on to the plan's next stage as one run, never split.
    /// `true` when it went on; `false` when the run could not be acted on
    /// here or is not an idea waiting on its plan.
    pub(crate) fn factory_approve_as_one(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return false;
        };
        let step = live.run.approve_as_one(&live.blueprint, &now);
        if step == Step::Park {
            return false;
        }
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        self.save_factory_run(run_id, cx);
        self.set_note(format!("‘{task}’: the plan is built as one pull request."));
        self.apply_factory_step(run_id, step, window, cx);
        true
    }

    /// Run the stage run `run_id` stopped at again, in a new attempt.
    pub(crate) fn factory_retry(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.factory_retry_with(run_id, None, window, cx);
    }

    /// [`Self::factory_retry`], with `accepted` the worktree's own git
    /// config as it was read for a Retry that takes it
    /// ([`retry_takes_git_config`]): such a Retry reads it first
    /// ([`Self::factory_read_config_then_retry`]) and only then retries,
    /// keeping it as the record before the stage launches. Should the run
    /// no longer take it by then (retried meanwhile), nothing happens.
    fn factory_retry_with(
        &mut self,
        run_id: &str,
        accepted: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        if let Some(idea) = self.factory_chain_of(run_id) {
            return self.factory_retry_chain(&idea, run_id, accepted, window, cx);
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let accepted = match (retry_takes_git_config(&live.run), accepted) {
            (true, None) => return self.factory_read_config_then_retry(run_id, window, cx),
            (false, Some(_)) => return,
            (_, accepted) => accepted,
        };
        let before = live.run.attempts.len();
        // A plan that could not be split is told why.
        let note = split_retry_note(&live.run, &live.blueprint);
        let step = live.run.retry(&live.blueprint, note.as_deref(), &now);
        if step != Step::Park
            && let Some(state) = accepted
        {
            live.run.git_config = Some(state);
        }
        self.save_factory_run(run_id, cx);
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// For a Retry of `run_id` that takes its worktree's own git config:
    /// read it off the UI thread ([`current_git_config`]), then retry with
    /// it ([`Self::factory_retry_with`]). A config that can't be read
    /// leaves the run as it is, with a note.
    fn factory_read_config_then_retry(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let repo_root = self.factory_repo_root(run_id);
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let read = cx
                .background_spawn(async move { current_git_config(repo_root.as_deref(), &cwd) })
                .await;
            view.update_in(cx, |ws, window, cx| match read {
                Ok(state) => ws.factory_retry_with(&run_id, Some(state), window, cx),
                Err(note) => {
                    ws.set_error_note(format!("‘{task}’: could not read the worktree's git config: {note}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The idea whose chain run `run_id` is in: an item's idea, or the run
    /// itself once it was split into items. `None` for any other run.
    fn factory_chain_of(&self, run_id: &str) -> Option<String> {
        let run = &self.factory.runs.get(run_id)?.run;
        if let Some(parent) = &run.parent {
            return Some(parent.clone());
        }
        self.factory
            .runs
            .values()
            .any(|l| l.run.parent.as_deref() == Some(run_id))
            .then(|| run_id.to_string())
    }

    /// Retry on a run of idea `idea`'s chain (`run_id`, the idea or an
    /// item): a stopped idea resumes at its first item that did not
    /// complete ([`Run::retry_idea`]); otherwise the item retried is
    /// `run_id` ([`Run::retry_item`]). The step goes to the item that
    /// resumed.
    fn factory_retry_chain(
        &mut self,
        idea: &str,
        run_id: &str,
        accepted: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get(idea).filter(|l| l.held()) else {
            return;
        };
        let bp = live.blueprint.clone();
        let mut idea_run = live.run.clone();
        let mut items = self.factory_chain_items(idea);
        let (k, step) = if idea_run.is_stopped() {
            let Some(k) = first_open_item(&items, idea) else {
                return;
            };
            (k, idea_run.retry_idea(&mut items, &bp, None, &now))
        } else {
            let Some(k) = self.factory.runs.get(run_id).and_then(|l| l.run.item) else {
                return;
            };
            (k, Run::retry_item(&mut items, idea, k, &bp, None, &now))
        };
        if step == Step::Park {
            return;
        }
        let Some(target) = items.iter().find(|r| r.item == Some(k)).map(|r| r.id.clone()) else {
            return;
        };
        // As [`Self::factory_retry_with`] does, judged on the item as it
        // stopped. The config it takes is the whole chain's: the idea's
        // and every item's still to run, which share the worktree.
        let takes_config = self.factory.runs.get(&target).is_some_and(|l| retry_takes_git_config(&l.run));
        match (takes_config, accepted) {
            (true, None) => return self.factory_read_config_then_retry(run_id, window, cx),
            (false, Some(_)) => return,
            (_, Some(state)) => accept_chain_git_config(&mut idea_run, &mut items, &state),
            (false, None) => {}
        }
        let before = self
            .factory
            .runs
            .get(&target)
            .map_or(0, |l| l.run.attempts.len());
        if let Some(live) = self.factory.runs.get_mut(idea)
            && live.run != idea_run
        {
            live.run = idea_run;
            self.save_factory_run(idea, cx);
        }
        self.factory_put_chain_items(items, cx);
        self.close_replaced_tab(&target, before, window, cx);
        self.apply_factory_step(&target, step, window, cx);
    }

    /// Send the user's `text` as feedback on the stage `run_id` is waiting
    /// on, rerunning it with the feedback. `true` when the feedback was
    /// taken; `false` when the run could not be acted on here or was not
    /// waiting for approval.
    pub(crate) fn factory_send_feedback(
        &mut self,
        run_id: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return false;
        };
        let before = live.run.attempts.len();
        let step = live.run.send_feedback(&live.blueprint, text, &now);
        let taken = step != Step::Park;
        self.save_factory_run(run_id, cx);
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
        taken
    }

    /// Send the reviewer's `answers` to the open questions of the stage
    /// `run_id` is waiting on, with `note`, rerunning it with them as its
    /// feedback. `true` when they were taken; `false` when the run could
    /// not be acted on here or was not waiting for approval.
    pub(crate) fn factory_send_answers(
        &mut self,
        run_id: &str,
        answers: Vec<ReviewAnswer>,
        note: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return false;
        };
        let before = live.run.attempts.len();
        let step = live.run.send_answers(&live.blueprint, answers, note, &now);
        let taken = step != Step::Park;
        self.save_factory_run(run_id, cx);
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
        taken
    }

    /// Approve the stage run `run_id` is waiting on with `answers`, every
    /// one its recommendation, kept on the approved attempt. `true` when it
    /// was approved; `false` when the run could not be acted on here, was
    /// not waiting for approval, or an answer was not the recommendation.
    pub(crate) fn factory_approve_with(
        &mut self,
        run_id: &str,
        answers: Vec<ReviewAnswer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return false;
        };
        let step = live.run.approve_with(&live.blueprint, answers, &now);
        let taken = step != Step::Park;
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
        taken
    }

    /// Answer the question run `run_id`'s agent asked: the same attempt
    /// resumes, and its agent is told where the answer is. An agent that
    /// turns out gone gets the answer in a fresh attempt instead. `true`
    /// when the answer was taken; `false` when the run could not be acted
    /// on here or was not asking.
    pub(crate) fn factory_answer(
        &mut self,
        run_id: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_actionable(run_id, cx) {
            return false;
        }
        let now = super::now_stamp();
        let Some(live) = self
            .factory
            .runs
            .get_mut(run_id)
            .filter(|l| l.held() && l.run.is_asking())
        else {
            return false;
        };
        let step = live.run.answer(text, &now);
        let taken = step != Step::Park;
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
        taken
    }

    /// After an action began a new attempt of the stage `run_id` stopped at
    /// (Retry, Send feedback, an answer its agent never got), close the tab
    /// of the attempt it replaces: an agent still running there would work
    /// the worktree beside the new one. `attempts_before` is the run's
    /// attempt count before the action; nothing began, nothing closes.
    fn close_replaced_tab(
        &mut self,
        run_id: &str,
        attempts_before: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        if attempts_before == 0 || live.run.attempts.len() <= attempts_before {
            return;
        }
        let Some(tab_id) = live.run.attempts[attempts_before - 1].tab_id else {
            return;
        };
        let key = live.member_key.clone();
        self.close_tab_in(&key, tab_id, window, cx);
    }

    /// For [`Self::linear_flush`]: mark `event` posted on run `run_id` and
    /// save the run, giving the ticket or issue of its task to post it on;
    /// `None` when the task has neither or the run already posted it.
    pub(super) fn factory_take_ticket_event(
        &mut self,
        run_id: &str,
        event: &::linear::Event,
        cx: &mut App,
    ) -> Option<TicketTarget> {
        let tasks_root = self.data_dir.join("tasks");
        let live = self.factory.runs.get_mut(run_id)?;
        // Linear wins for a task that somehow has both.
        let target = worktrees::read_task_linear(&tasks_root, &live.task_slug)
            .map(TicketTarget::Linear)
            .or_else(|| worktrees::read_task_github(&tasks_root, &live.task_slug).map(TicketTarget::GitHub))?;
        if !super::linear::take_event(&mut live.run.linear_posted, event) {
            return None;
        }
        self.save_factory_run(run_id, cx);
        Some(target)
    }

    /// Write `run_id`'s `run.json`. Called after every change to a run,
    /// before the UI hears of it. The Factory board is re-read with it, so
    /// the sidebar entry and an open view show the change; the caller's own
    /// notify repaints them.
    fn save_factory_run(&mut self, run_id: &str, cx: &mut App) {
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        live.ended_at = match (live.run.is_active(), live.ended_at) {
            (true, _) => None,
            (false, at) => at.or_else(|| Some(Instant::now())),
        };
        let dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &live.task_slug);
        if let Err(e) = ::factory::save_run(&dir, &live.run) {
            log::warn!("could not save factory run {run_id}: {e}");
        }
        // A run still saved after its task was archived: its task's cached
        // entries are read again.
        let slug = live.task_slug.clone();
        self.factory_load.drop_archived(&mut self.factory_archived, &slug);
        self.retitle_factory_tabs(run_id, cx);
        self.reload_factory_board(cx);
    }

    /// Do what `step` says for `run_id`, whose state change is already saved.
    /// A step that launches an agent or a foreman job waits in the queue
    /// instead while the cap on active runs is full; Answer and Correct go
    /// to the agent already open. Then queued runs start while slots are
    /// free, as one may have just freed.
    fn apply_factory_step(
        &mut self,
        run_id: &str,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let launches = matches!(step, Step::Start { .. } | Step::Foreman { .. });
        let runs = self.factory_queue_runs();
        // A Restack is switching the task's worktree between branches: the
        // run waits in line until it is done.
        let restacking = self
            .factory
            .runs
            .get(run_id)
            .is_some_and(|l| self.factory.restacking.contains(&l.run.task_id));
        // A catch-up stage waits, too, for the app jobs on the worktree.
        let jobs_busy = self.factory.runs.get(run_id).is_some_and(|l| {
            sync_waits_on_jobs(&l.run, &l.blueprint, self.factory.worktree_jobs.busy(&l.run.task_id))
        });
        if launches && (restacking || jobs_busy) {
            self.factory_queue_run(run_id, false, cx);
        } else if launches && cap_full(&runs, run_id, self.prefs.factory_max_active) {
            self.factory_queue_run(run_id, true, cx);
        } else {
            self.launch_factory_step(run_id, step, window, cx);
        }
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// Save `run_id` and do `step`, the step the result just applied to its
    /// attempt `index` took: at once, unless that result finished the
    /// verify stage Done, whose routing waits for the app's job on it
    /// ([`Self::factory_after_verify`]), saving the run only then. Should
    /// the app quit meanwhile, the verify result is read again on reload.
    fn factory_route_result(
        &mut self,
        run_id: &str,
        index: usize,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let verified = self
            .factory
            .runs
            .get(run_id)
            .is_some_and(|l| verify_finished(&l.run, &l.blueprint, index));
        if verified {
            return self.factory_after_verify(run_id, index, step, window, cx);
        }
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Verify attempt `index` of `run_id` finished Done, taking `step`: off
    /// the UI thread, read the change it verified and keep the skill
    /// ([`after_verify`]); then record both ([`record_after_verify`]), save
    /// the run and do `step`, unless the run moved meanwhile
    /// ([`verify_step_due`]).
    fn factory_after_verify(
        &mut self,
        run_id: &str,
        index: usize,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let store = skill_store(&self.data_dir);
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let outcome = match live.run.attempts.get(index).and_then(|a| a.result.as_ref()) {
            Some(::factory::StageResult::Done { outputs, .. }) => ::factory::verify_outcome(outputs),
            _ => {
                self.save_factory_run(run_id, cx);
                return self.apply_factory_step(run_id, step, window, cx);
            }
        };
        let works = outcome.works == ::factory::Works::Works;
        let gotchas = outcome.gotchas;
        let save = repo_root.as_deref().map(|root| SkillSave {
            store,
            key: ::factory::repo_key(root),
            source: live.skills.as_ref().map(|s| s.source.clone()),
        });
        let cwd = live.cwd.clone();
        let base = live.run.base.clone();
        let attempts = live.run.attempts.len();
        let state = live.run.state.clone();
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let done = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    let runner = linked(&link, hardened);
                    after_verify_guarded(&link, &runner, &cwd, base.as_deref(), save.as_ref(), works, &gotchas)
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                let Some(live) = ws.factory.runs.get_mut(&run_id) else {
                    return;
                };
                let due = verify_step_due(&live.run, attempts, &state);
                // Left changes fail the stage the step began (its Retry
                // starts it again, on a tree cleaned by hand). A step that
                // began none (verify routed to the end, or to an approval)
                // goes ahead, the note told.
                let running = matches!(live.run.state, RunState::Running { .. });
                match done {
                    Ok(done) => {
                        record_after_verify(&mut live.run, index, &done);
                        ws.save_factory_run(&run_id, cx);
                        match (due, &done.left) {
                            (false, _) => {}
                            (true, Some(note)) if running => ws.fail_factory_run(&run_id, note, window, cx),
                            (true, left) => {
                                if let Some(note) = left {
                                    let task = ws.factory_task(&run_id).map(|(n, _)| n).unwrap_or_default();
                                    ws.set_error_note(format!("‘{task}’: {note}"));
                                }
                                ws.apply_factory_step(&run_id, step, window, cx);
                            }
                        }
                    }
                    Err(note) if due => ws.fail_factory_run(&run_id, &note, window, cx),
                    Err(_) => {}
                }
            })
            .ok();
        })
        .detach();
    }

    /// The runs the queue and the cap see: those this instance drives (holds
    /// the lease on) whose saved workflow could be read. Runs another
    /// instance drives are neither counted nor started, so the Dev and
    /// release builds, which share the run files, each enforce the cap on
    /// their own runs.
    fn factory_queue_runs(&self) -> Vec<CapRun<'_>> {
        self.factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken)
            .map(|l| (&l.run, &l.blueprint))
            .collect()
    }

    /// Queue `run_id`, which was about to launch its current attempt: it
    /// keeps that attempt, and [`Run::dequeue`] starts it once a slot frees.
    /// `full`: it waits because the cap is full, which a note says.
    fn factory_queue_run(&mut self, run_id: &str, full: bool, cx: &mut App) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.run.state = RunState::Queued {
            since: super::now_stamp(),
        };
        live.launched_at = None;
        live.idle_since = None;
        self.save_factory_run(run_id, cx);
        if let Some((task, _)) = self.factory_task(run_id).filter(|_| full) {
            self.set_note(format!(
                "‘{task}’: the factory run is queued; it starts when a running one finishes (Settings → Factory)."
            ));
        }
    }

    /// Start queued runs, oldest first, while the cap leaves slots free
    /// ([`queue_next`]), each where it was queued ([`Run::dequeue`]). It
    /// recounts after every start; a step applied by a start (one that fails
    /// at once) does not start any itself.
    pub(crate) fn factory_drain_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory.draining {
            return;
        }
        self.factory.draining = true;
        let mut tried = std::collections::HashSet::new();
        let kinds: HashMap<String, AgentKind> = self
            .task_store
            .tasks()
            .iter()
            .map(|t| (t.id.clone(), t.agent_kind.clone()))
            .collect();
        loop {
            let holding = holding_runs(self.factory.runs.values(), self.task_store.tasks());
            let held = held_agents(&holding);
            let mut runs = self.factory_queue_runs();
            // A restacking task's runs stay in line until it is done; a
            // catch-up stage, until the app jobs on its worktree return.
            runs.retain(|(r, bp)| {
                let busy = self.factory.worktree_jobs.busy(&r.task_id);
                !(matches!(r.state, RunState::Queued { .. })
                    && (self.factory.restacking.contains(&r.task_id) || queued_waits_on_jobs(r, bp, busy)))
            });
            let agent_of = |r: &Run, bp: &Blueprint| {
                kinds.get(&r.task_id).and_then(|k| queued_agent(r, bp, k))
            };
            // A limited run's continue on its way has its slot already, and
            // one whose limit is due goes before the queue.
            let reserved = self.factory_limit_reserved() + self.factory_limits_due().len();
            if free_slots(&runs, self.prefs.factory_max_active, reserved) == 0 {
                break;
            }
            let next = queue_next(&runs, self.prefs.factory_max_active, &held, agent_of)
                .into_iter()
                .find(|id| !tried.contains(id));
            let Some(id) = next else {
                break;
            };
            tried.insert(id.clone());
            let now = super::now_stamp();
            let Some(live) = self.factory.runs.get_mut(&id) else {
                continue;
            };
            let step = live.run.dequeue(&live.blueprint, &now);
            if step == Step::Park {
                continue;
            }
            self.save_factory_run(&id, cx);
            self.launch_factory_step(&id, step, window, cx);
            cx.notify();
        }
        self.factory.draining = false;
    }

    /// [`Self::apply_factory_step`] past the queue. An item's stage starts
    /// only once the worktree is on the item's branch
    /// ([`prepare_item_unless_rebasing`]).
    fn launch_factory_step(
        &mut self,
        run_id: &str,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stage = match &step {
            Step::Start { stage, .. } | Step::Foreman { stage } => Some(stage.clone()),
            _ => None,
        };
        match (stage, self.factory_item_branches(run_id)) {
            (Some(stage), Some(branches)) => {
                self.prepare_then_launch(run_id, stage, step, branches, window, cx)
            }
            _ => self.launch_factory_step_now(run_id, step, window, cx),
        }
    }

    /// For an item run: its worktree, its branch and the branch it is cut
    /// from ([`item_source`]). `None` for any other run, or when the task's
    /// member is gone (the stage then fails as it would anyway).
    fn factory_item_branches(&self, run_id: &str) -> Option<(PathBuf, String, String)> {
        let live = self.factory.runs.get(run_id)?;
        let k = live.run.item?;
        let task_branch = &self.factory_member(run_id)?.branch;
        Some((
            live.cwd.clone(),
            ::factory::item_branch(task_branch, k),
            item_source(task_branch, k),
        ))
    }

    /// Put the worktree on item `run_id`'s branch off the UI thread, then
    /// launch `step` (of `stage`), or fail the item with the note. Should
    /// the run have left that stage meanwhile (Stop, Retry), nothing runs.
    fn prepare_then_launch(
        &mut self,
        run_id: &str,
        stage: String,
        step: Step,
        (cwd, branch, from): (PathBuf, String, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let attempts = live.run.attempts.len();
        // One preparation per attempt: a tick meanwhile neither starts a CI
        // watcher nor prepares again.
        if live.preparing == Some(attempts) {
            return;
        }
        live.preparing = Some(attempts);
        let task_id = live.run.task_id.clone();
        // The cut point as the job starts, which a cut found by it may only
        // move forward from (R31).
        let old_cut = live.run.cut_from.clone();
        let read_cut = old_cut.clone();
        self.factory.worktree_jobs.begin(&task_id);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let prepared = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    link.guard(|| {
                        let git = GitWorktrees::new(linked(&link, hardened));
                        // A conflict stage starts mid-rebase, as the
                        // worktree is.
                        prepare_item_unless_rebasing(&git, &cwd, &branch, &from)
                            .map(|cut| cut.filter(|c| cut_moves(&git, &cwd, old_cut.as_deref(), c)))
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Returned, whatever became of the run: Restack may run.
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
                if let Some(live) = ws.factory.runs.get_mut(&run_id)
                    && live.preparing == Some(attempts)
                {
                    live.preparing = None;
                }
                // The branch is cut whatever became of the stage: its cut
                // point is kept (R29).
                if let Ok(Some(cut)) = &prepared {
                    ws.factory_keep_cut(&run_id, read_cut.as_deref(), cut, cx);
                }
                let still = ws.factory.runs.get(&run_id).is_some_and(|l| {
                    l.held()
                        && l.run.attempts.len() == attempts
                        && matches!(&l.run.state, RunState::Running { stage: s } if *s == stage)
                });
                if !still {
                    // Stopped or marked done while this held the worktree:
                    // the abort it skipped then runs now, before the
                    // chain's next item may take the worktree (it waits on
                    // the abort's job, [`queued_waits_on_jobs`]).
                    ws.factory_abort_left_rebase(&run_id, cx);
                    return;
                }
                match prepared {
                    Ok(_) => ws.launch_factory_step_now(&run_id, step, window, cx),
                    Err(note) => ws.fail_factory_run(&run_id, &note, window, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// [`Self::launch_factory_step`] once the worktree is ready.
    fn launch_factory_step_now(
        &mut self,
        run_id: &str,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            Step::Start { stage, attempt } => {
                self.start_factory_stage(run_id, &stage, attempt, window, cx)
            }
            Step::Foreman { stage } => {
                let job = self
                    .factory
                    .runs
                    .get(run_id)
                    .map(|l| foreman_job(&l.blueprint, &stage));
                match job {
                    Some(ForemanJob::Deliver) => self.run_factory_deliver(run_id, window, cx),
                    Some(ForemanJob::OpenPr) => self.run_factory_open_pr(run_id, window, cx),
                    Some(ForemanJob::WatchCi) => self.run_factory_watch_ci(run_id, window, cx),
                    Some(ForemanJob::SyncBase) => self.run_factory_sync_base(run_id, window, cx),
                    None => {}
                }
            }
            Step::Correct { message } => {
                self.correct_factory_stage(run_id, &message, window, cx)
            }
            Step::Answer { text } => self.answer_factory_stage(run_id, &text, window, cx),
            Step::Split => self.factory_split(run_id, window, cx),
            Step::Park => self.factory_parked(run_id, cx),
            Step::Fail => self.factory_failed(run_id, cx),
            Step::Finish => {
                self.save_factory_run(run_id, cx);
                self.factory_alert(run_id, crate::notifier::AgentAlert::Finished);
                self.factory_chain_finished(run_id, cx);
            }
        }
    }

    /// The plan of idea `run_id` was approved: read the branch item 1
    /// catches up with off the UI thread, then split the idea
    /// ([`Self::factory_split_with`]).
    fn factory_split(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(run_id).filter(|l| l.held()) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let default_ref = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    split_default_ref(&link, linked(&link, hardened), &cwd)
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                if ws.factory_on_attempts(&run_id, attempts) {
                    match default_ref {
                        Ok(default_ref) => ws.factory_split_with(&run_id, &default_ref, window, cx),
                        Err(note) => ws.fail_factory_run(&run_id, &note, window, cx),
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Split idea `run_id` into its item runs ([`split_idea`]), each saved
    /// with a copy of the idea's workflow and leased here, and start item 1
    /// through the queue. A plan that cannot be split fails the plan stage
    /// (Retry tells the planner why); items that cannot be saved leave the
    /// idea waiting for approval, with a note.
    fn factory_split_with(
        &mut self,
        run_id: &str,
        default_ref: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let Some(task_branch) = self.factory_member(run_id).map(|m| m.branch.clone()) else {
            self.set_error_note(format!("‘{task}’: the task's worktree is gone."));
            cx.notify();
            return;
        };
        let now = super::now_stamp();
        let tasks_root = self.data_dir.join("tasks");
        let Some(live) = self
            .factory
            .runs
            .get_mut(run_id)
            .filter(|l| l.held() && matches!(l.run.state, RunState::AwaitingApproval { .. }))
        else {
            return;
        };
        let mut idea = live.run.clone();
        let items = match split_idea(&mut idea, &live.blueprint, &now, &task_branch, default_ref) {
            Ok(items) => items,
            Err(_) => {
                live.run = idea;
                self.factory_failed(run_id, cx);
                cx.notify();
                return;
            }
        };
        let runs_dir = ::factory::runs_dir(&tasks_root, &live.task_slug);
        let leases = match write_split_items(&runs_dir, run_id, &live.blueprint, &items) {
            Ok(leases) => leases,
            Err(e) => {
                self.set_error_note(format!(
                    "‘{task}’: could not split the plan into items ({e}). Approve it again to retry."
                ));
                cx.notify();
                return;
            }
        };
        live.run = idea;
        let count = items.len();
        let parent = &self.factory.runs[run_id];
        let lives: Vec<LiveRun> = items
            .into_iter()
            .zip(leases)
            .map(|(item, lease)| item_live(parent, item, Some(lease)))
            .collect();
        for live in lives {
            self.factory.runs.insert(live.run.id.clone(), live);
        }
        self.save_factory_run(run_id, cx);
        self.set_note(format!(
            "‘{task}’: the plan is split into {count} PRs, built one after another."
        ));
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// The item and idea of item run `run_id`: `(idea id, k)`.
    fn factory_item_of(&self, run_id: &str) -> Option<(String, u32)> {
        let run = &self.factory.runs.get(run_id)?.run;
        Some((run.parent.clone()?, run.item?))
    }

    /// Item `run_id` completed: its idea's next item is queued and the
    /// later ones held wait on it ([`::factory::chain_advance`]), or, once every item completed, the
    /// idea is too.
    fn factory_chain_finished(&mut self, run_id: &str, cx: &mut App) {
        let Some((idea_id, k)) = self.factory_item_of(run_id) else {
            return;
        };
        let mut items = self.factory_chain_items(&idea_id);
        // The next item is queued and the later ones held now wait on it;
        // each saved where this instance drives it.
        if ::factory::chain_advance(&mut items, &idea_id, k, &super::now_stamp()).is_some() {
            self.factory_put_chain_items(items, cx);
            return;
        }
        let refs: Vec<&Run> = items.iter().collect();
        let built = self
            .factory
            .runs
            .get(&idea_id)
            .is_some_and(|l| l.held() && chain_built(&l.run, &refs));
        if !built {
            return;
        }
        if let Some(live) = self.factory.runs.get_mut(&idea_id) {
            live.run.state = RunState::Completed;
        }
        self.save_factory_run(&idea_id, cx);
        if let Some((task, _)) = self.factory_task(&idea_id) {
            self.set_note(format!("‘{task}’: every item of the plan is built."));
        }
    }

    /// Item `run_id` failed or waits for you: the items after it wait on it
    /// ([`::factory::chain_hold`]).
    fn factory_chain_hold(&mut self, run_id: &str, cx: &mut App) {
        let Some((idea_id, k)) = self.factory_item_of(run_id) else {
            return;
        };
        let stuck = self.factory.runs.get(run_id).is_some_and(|l| {
            matches!(
                l.run.state,
                RunState::Failed { .. } | RunState::NeedsYou { .. } | RunState::AwaitingApproval { .. }
            )
        });
        if !stuck {
            return;
        }
        let mut items = self.factory_chain_items(&idea_id);
        ::factory::chain_hold(&mut items, &idea_id, k);
        self.factory_put_chain_items(items, cx);
    }

    /// The task name and agent kind of `run_id`'s task.
    fn factory_task(&self, run_id: &str) -> Option<(String, AgentKind)> {
        let live = self.factory.runs.get(run_id)?;
        let task = self.task_store.get(&live.run.task_id)?;
        Some((task.name.clone(), task.agent_kind.clone()))
    }

    /// The agent `run_id`'s current attempt runs on (see [`attempt_agent`]),
    /// the one its tab was opened for.
    fn factory_stage_agent(&self, run_id: &str) -> Option<AgentKind> {
        let live = self.factory.runs.get(run_id)?;
        let (_, task_kind) = self.factory_task(run_id)?;
        Some(match live.run.current() {
            Some(cur) => attempt_agent(&live.blueprint, cur, &task_kind),
            None => task_kind,
        })
    }

    /// Open the agent tab for `run_id`'s new stage attempt.
    fn start_factory_stage(
        &mut self,
        run_id: &str,
        stage: &str,
        attempt: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let task_id = live.run.task_id.clone();
        let member_key = live.member_key.clone();
        let cwd = live.cwd.clone();
        // A stale member resolves to the home member or the coordinator, so
        // the target must be exactly the member the run started on.
        let target = a2a_broker::parse_task_member_pane_key(&member_key)
            .and_then(|(_, worktree_id)| {
                self.resolve_selection(&Selection::Task {
                    task_id: task_id.clone(),
                    member_id: Some(worktree_id.to_string()),
                })
            })
            .filter(|t| t.key == member_key);
        let (Some(target), Some((_, task_kind))) = (target, self.factory_task(run_id)) else {
            return self.fail_factory_run(run_id, "the task's worktree is gone", window, cx);
        };
        let (kind, flags) = match stage_launch_agent(&live.blueprint, &live.run, stage, &task_kind) {
            Ok(agent) => agent,
            Err(reason) => return self.fail_factory_run(run_id, &reason, window, cx),
        };
        let repo_root = self.factory_repo_root(run_id);
        // The verify stage is handed its skills and a port, as an input its
        // prompt shows.
        let store = skill_store(&self.data_dir);
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            match prepare_verify_launch(live, stage, &store, repo_root.as_deref()) {
                Ok(None) => {}
                Ok(Some(review)) => return self.factory_hold_for_skill(run_id, review, window, cx),
                Err(reason) => return self.fail_factory_run(run_id, &reason, window, cx),
            }
        }
        // No git runs in a worktree whose git link was changed (see
        // factory_link), and no agent starts there: the launch checks it,
        // off the UI thread, before it runs anything in the worktree
        // (`.harness/`'s local exclude too), and a wrong one fails the
        // stage ([`Self::factory_stage_link_refused`]).
        let link = super::state::StageLink {
            repo_root,
            worktree: cwd.clone(),
            git_config: self.factory_git_config(run_id),
        };
        let dir = ::factory::stage_dir(&cwd, run_id, stage, attempt);
        let prompt = {
            let live = &self.factory.runs[run_id];
            let Some(cur) = live.run.current() else {
                return;
            };
            ::factory::render_stage_prompt(
                &live.blueprint,
                &live.run,
                cur,
                &dir.join("result.json"),
            )
        };
        let prompt_path = match ::factory::prepare_stage_dir(&cwd, &dir, &prompt) {
            Ok((prompt_path, _)) => prompt_path,
            Err(e) => {
                let reason = format!("could not write the {stage} prompt ({e})");
                return self.fail_factory_run(run_id, &reason, window, cx);
            }
        };
        let runs_dir = {
            let slug = &self.factory.runs[run_id].task_slug;
            ::factory::runs_dir(&self.data_dir.join("tasks"), slug)
        };
        if let Err(e) = ::factory::keep_prompt(&runs_dir, run_id, stage, attempt, &prompt) {
            log::warn!("could not keep the {stage} prompt of factory run {run_id}: {e}");
        }
        let unattended = stage_unattended(
            self.factory.runs[run_id].blueprint.permissions,
            super::factory_trust::AgentHomes::from_env,
            Some(super::factory_trust::pretrust_ledger(&self.data_dir)),
        );
        let first = super::state::FirstTurn::Stage {
            prompt: ::factory::launch_line(&prompt_path),
            flags,
            unattended,
            link: Some(link),
        };
        let title = stage_tab_title(&agent_short_name(&kind), stage, false);
        let Some(tab_id) =
            self.open_agent_tab_at(target, kind, Some(first), Some(title), window, cx)
        else {
            let reason = format!("could not open an agent tab for the {stage} stage");
            return self.fail_factory_run(run_id, &reason, window, cx);
        };
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if let Some(cur) = live.run.current_mut() {
                cur.tab_id = Some(tab_id);
            }
            live.probe = ResultProbe::new();
            live.idle_since = None;
            live.launched_at = Some(Instant::now());
            live.seen_record = false;
            live.reloaded = false;
            live.typing_answer = None;
        }
        self.save_factory_run(run_id, cx);
    }

    /// The stage tab `tab_id` in pane set `key` launched nothing: its
    /// worktree's git link is wrong (`note`, see `factory_link`). The tab
    /// closes, and the run whose current attempt it was fails with the note.
    pub(crate) fn factory_stage_link_refused(
        &mut self,
        key: &str,
        tab_id: u64,
        note: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run_id = self
            .factory
            .runs
            .values()
            .find(|l| l.member_key == key && l.run.current().and_then(|a| a.tab_id) == Some(tab_id))
            .map(|l| l.run.id.clone());
        if let Some(pane) = self.panes.get_mut(key)
            && let Some(ix) = pane.tabs.iter().position(|t| t.id == tab_id)
        {
            pane.remove_tab_at(ix);
        }
        self.pending_agent_launches.remove(&tab_id);
        self.save_panes(cx);
        cx.notify();
        match run_id {
            Some(run_id) => self.fail_factory_run(&run_id, note, window, cx),
            None => log::warn!("a factory stage tab was not launched: {note}"),
        }
    }

    /// Fail `run_id`'s running stage for a reason of the app's own.
    fn fail_factory_run(
        &mut self,
        run_id: &str,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let step = foreman_fail(&mut live.run, &live.cwd, reason, &now);
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Tell the stage's agent its result was rejected, after removing it so
    /// the rewrite is the next file the probe sees. The reason quotes the
    /// agent's own result, so it goes into `correction.md` next to the
    /// result file and only a fixed line naming that file is typed.
    fn correct_factory_stage(
        &mut self,
        run_id: &str,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let Some((_, result_path)) = attempt_paths(live) else {
            return;
        };
        match std::fs::remove_file(&result_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("could not remove {}: {e}", result_path.display()),
        }
        live.probe = ResultProbe::new();
        live.idle_since = None;
        let correction_path = result_path.with_file_name("correction.md");
        if let Err(e) = ::factory::write_stage_file(&correction_path, format!("{message}\n").as_bytes()) {
            live.run
                .foreman_failed(&format!("could not write the correction ({e})"), &now);
            return self.factory_failed(run_id, cx);
        }
        self.save_factory_run(run_id, cx);
        let text = correction_line(&correction_path, &result_path);
        self.type_into_stage(run_id, text, false, window, cx);
    }

    /// Give the stage's resumed agent the user's answer to its question,
    /// after removing its `ask` result so the next file the probe sees is
    /// the agent's new one. The answer is the user's own text, so it goes
    /// into `answer.md` next to the result file and only a fixed line
    /// naming that file is typed.
    fn answer_factory_stage(
        &mut self,
        run_id: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let Some((_, result_path)) = attempt_paths(live) else {
            return;
        };
        match std::fs::remove_file(&result_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("could not remove {}: {e}", result_path.display()),
        }
        live.probe = ResultProbe::new();
        live.idle_since = None;
        let answer_path = result_path.with_file_name("answer.md");
        if let Err(e) = write_answer(&answer_path, text) {
            live.run
                .foreman_failed(&format!("could not write the answer ({e})"), &now);
            return self.factory_failed(run_id, cx);
        }
        live.typing_answer = Some(text.to_string());
        self.save_factory_run(run_id, cx);
        let line = answer_line(&answer_path, &result_path);
        self.type_into_stage(run_id, line, false, window, cx);
    }

    /// Type `text` into the current attempt's tab, but only once its agent
    /// is known to be running there. After an agent exits its tab falls
    /// back to a shell, which would run the line as a command; then, or
    /// with no evidence either way, the run parks instead (or, for an
    /// answer, goes to a fresh attempt). `nudge`: `text` is a nudge, already
    /// counted on the attempt, and taken back should it not be sent.
    fn type_into_stage(
        &mut self,
        run_id: &str,
        text: String,
        nudge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) else {
            return;
        };
        let attempt = live.run.attempts.len();
        let key = live.member_key.clone();
        let cwd = live.cwd.clone();
        let session = crate::tmux::session_name(&key, tab_id);
        if !self.has_tmux {
            // Without tmux nothing can type into the agent's terminal: an
            // answer goes to a fresh attempt at once (the live agent's tab
            // closes, see `gone_step`).
            let answering = live.typing_answer.is_some();
            if !self.direct_agent_alive(&cwd, tab_id, cx) {
                self.factory_agent_gone(run_id, attempt, tab_id, Some(false), nudge, window, cx);
            } else if answering {
                self.factory_agent_gone(run_id, attempt, tab_id, None, nudge, window, cx);
            } else {
                // A correction or nudge: as before, queued for a session
                // that may not be there.
                crate::tmux::send_keys_async(&session, &text);
            }
            return;
        }
        let run_id = run_id.to_string();
        let target = crate::conductor::AgentTarget::new(&cwd, Some(tab_id));
        cx.spawn_in(window, async move |view, cx| {
            let line = text.clone();
            let (alive, refused) = cx
                .background_spawn(async move {
                    let alive = super::state::tmux_agent_alive(&target, &key);
                    let sent = alive == Some(true) && crate::tmux::send_keys(&session, &text);
                    // `refused`: the agent was there and the keys were not taken.
                    (delivered(alive, sent), alive == Some(true) && !sent)
                })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                if alive == Some(true) {
                    ws.factory_typed(&run_id, attempt, tab_id);
                    // An answer delivered lets the header offer Pause again.
                    cx.notify();
                } else if !(refused
                    && ws.factory_send_failed(&run_id, attempt, tab_id, line, nudge, window, cx))
                {
                    ws.factory_agent_gone(&run_id, attempt, tab_id, alive, nudge, window, cx);
                }
            });
        })
        .detach();
    }

    /// `type_into_stage` found the agent running but its keys were not
    /// taken: a nudge, correction or resume is sent once more at the next
    /// tick ([`send_failed`]), and the run parks with [`type_failed_note`]
    /// if that fails too. `false`, with nothing done, when this is not such
    /// a send (an answer being typed has its own handling, as does a
    /// stalled run or an agent of no known kind).
    #[allow(clippy::too_many_arguments)]
    fn factory_send_failed(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        text: String,
        nudge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_on_attempt(run_id, attempt, tab_id) {
            // The run moved on: this send is nobody's now.
            return true;
        }
        let kind = self.factory_stage_agent(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return true;
        };
        let (Some(kind), None, true) = (
            kind,
            live.typing_answer.as_ref(),
            matches!(live.run.state, RunState::Running { .. }),
        ) else {
            return false;
        };
        if send_failed(&mut live.resend, text, nudge, attempt) == SendFailed::Retry {
            return true;
        }
        if nudge {
            take_back_nudge(&mut live.run);
        }
        let note = type_failed_note(&run_stage(&live.run), SEND_FAILED);
        self.factory_park_on_screen(run_id, &note, "unknown", &kind, window, cx);
        true
    }

    /// Whether run `run_id` is still on the attempt `type_into_stage` typed
    /// to: the same number of attempts, the current one in tab `tab_id`.
    fn factory_on_attempt(&self, run_id: &str, attempt: usize, tab_id: u64) -> bool {
        self.factory.runs.get(run_id).is_some_and(|live| {
            live.run.attempts.len() == attempt
                && live.run.current().and_then(|a| a.tab_id) == Some(tab_id)
        })
    }

    /// `type_into_stage` found the agent running and sent its line: an
    /// answer being typed has been delivered.
    fn factory_typed(&mut self, run_id: &str, attempt: usize, tab_id: u64) {
        if !self.factory_on_attempt(run_id, attempt, tab_id) {
            return;
        }
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            live.typing_answer = None;
            live.resend = None;
        }
    }

    /// The agent `type_into_stage` was about to type to is gone (`alive`
    /// `Some(false)`) or could not be checked (`None`), and the run is still
    /// on that attempt and tab: park the run, or, when the line was the
    /// user's answer, give the answer to a fresh attempt. A `nudge` that
    /// was not sent is taken back; on a stalled run, which stays parked, a
    /// note says why nothing happened.
    #[allow(clippy::too_many_arguments)]
    fn factory_agent_gone(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        alive: Option<bool>,
        nudge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_on_attempt(run_id, attempt, tab_id) {
            return;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let answer = live.typing_answer.take();
        live.resend = None;
        if nudge {
            take_back_nudge(&mut live.run);
        }
        if !matches!(live.run.state, RunState::Running { .. }) {
            if nudge {
                let stalled = live.run.is_stalled().then(|| run_stage(&live.run));
                self.save_factory_run(run_id, cx);
                if let (Some(stage), Some((task, _))) = (stalled, self.factory_task(run_id)) {
                    self.set_note(nudge_gone_note(&task, &stage, alive));
                }
                cx.notify();
            }
            return;
        }
        match gone_step(answer.as_deref(), alive) {
            GoneAction::Stall(cause) => {
                live.run.stalled(cause, &now);
                self.factory_parked(run_id, cx);
                self.factory_drain_queue(window, cx);
            }
            GoneAction::AnswerFresh { close_tab } => {
                let text = answer.unwrap_or_default();
                // The agent may still be running there, about to carry on
                // without the answer.
                if close_tab {
                    let key = live.member_key.clone();
                    self.close_tab_in(&key, tab_id, window, cx);
                }
                let Some(live) = self.factory.runs.get_mut(run_id) else {
                    return;
                };
                let before = live.run.attempts.len();
                let step = live.run.answer_fresh(&live.blueprint, &text, &now);
                self.save_factory_run(run_id, cx);
                self.close_replaced_tab(run_id, before, window, cx);
                self.apply_factory_step(run_id, step, window, cx);
            }
        }
        cx.notify();
    }

    /// The run waits on the user: approval, an answer, or a stalled agent.
    fn factory_parked(&mut self, run_id: &str, cx: &mut App) {
        self.factory_parked_with(run_id, None, cx);
    }

    /// [`Self::factory_parked`], its notification saying `body` (why the
    /// agent stopped) in place of the usual line when given.
    /// Hold run `run_id`'s verify stage, just started, before its agent
    /// starts: its verification skill (`review`) waits for the owner's
    /// approval ([`Self::factory_approve_skill`]).
    fn factory_hold_for_skill(
        &mut self,
        run_id: &str,
        review: ::factory::SkillReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        log::info!(
            "factory run {run_id}: the {} verification skill at {} waits for approval",
            review.source,
            review.path.display()
        );
        live.run.hold_for_skill(review);
        live.idle_since = None;
        live.watch.parked();
        self.factory_parked_with(run_id, None, cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// **Approve skill** on run `run_id`, held for its verification skill
    /// ([`Self::factory_hold_for_skill`]): the skill is approved for the
    /// repo as it was shown (`shown`, the review the card drew), and the
    /// verify stage starts again. A skill that
    /// changed since is not approved: the run is held for it as it is now.
    pub(crate) fn factory_approve_skill(
        &mut self,
        run_id: &str,
        shown: &::factory::SkillReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(review) = self.factory.runs.get(run_id).and_then(|l| l.run.skill_review.clone()) else {
            return;
        };
        // Exactly the skill drawn: the run may be held for another since.
        if review != *shown {
            self.set_error_note(format!(
                "{} changed since it was shown; read it again before approving",
                shown.path.display()
            ));
            return cx.notify();
        }
        let Some(root) = self.factory_repo_root(run_id) else {
            return self.set_error_note("the task's repository is not known".to_string());
        };
        let store = skill_store(&self.data_dir);
        let key = ::factory::repo_key(&root);
        // Only the skill verify would use there, never a path the run's
        // record names alone.
        let resolved = self
            .factory
            .runs
            .get(run_id)
            .and_then(|l| ::factory::verify_skill(&l.cwd, &store, &key));
        if resolved.is_none_or(|(source, path)| source != review.source || path != review.path) {
            self.set_error_note(format!(
                "{} is not the verification skill this run's verify stage would use",
                review.path.display()
            ));
            return cx.notify();
        }
        match ::factory::approve_skill(&store, &key, &review) {
            Ok(true) => {
                self.factory_skill_approved(&key, &review, cx);
                self.factory_retry(run_id, window, cx)
            }
            Ok(false) => {
                let changed = format!(
                    "{} changed since it was shown; read it again before approving",
                    review.path.display()
                );
                let Some(cwd) = self.factory.runs.get(run_id).map(|l| l.cwd.clone()) else {
                    return;
                };
                let now = ::factory::skill_to_review(&cwd, &store, &::factory::repo_key(&root));
                match after_stale_approval(now) {
                    StaleApproval::Retry => return self.factory_retry(run_id, window, cx),
                    StaleApproval::Hold(now) => {
                        self.set_error_note(changed);
                        if let Some(live) = self.factory.runs.get_mut(run_id) {
                            live.run.skill_review = Some(now);
                            self.save_factory_run(run_id, cx);
                        }
                    }
                    StaleApproval::Stay => self.set_error_note(changed),
                }
                cx.notify();
            }
            Err(e) => self.set_error_note(format!("could not approve {}: {e}", review.path.display())),
        }
    }

    /// **Approve skill** on the card that asks for run `run_id`'s
    /// verification skill up front (`FactoryState::skill_asks`), before its
    /// verify stage: the skill is approved for the repo exactly as the card
    /// drew it (`shown`, [`early_approval`]), and that is all: the run keeps going, and its verify starts without
    /// stopping while the skill stays as it is. Nothing of the run changes,
    /// so this needs no hold on it. A skill that changed since it was shown
    /// is not approved: the card asks for it as it is now.
    pub(crate) fn factory_approve_early_skill(
        &mut self,
        run_id: &str,
        shown: &::factory::SkillReview,
        cx: &mut Context<Self>,
    ) {
        // Exactly the skill drawn: a board read may have replaced the ask
        // between the frame and the click.
        let current = self.factory.skill_asks.get(run_id);
        match early_approval(shown, current) {
            EarlyApproval::Approve => {}
            EarlyApproval::Gone => return cx.notify(),
            EarlyApproval::Changed => {
                self.set_error_note(format!(
                    "{} changed since it was shown; read it again before approving",
                    shown.path.display()
                ));
                self.reload_factory_board(cx);
                return cx.notify();
            }
        }
        let Some(ask) = current.cloned() else {
            return;
        };
        let store = skill_store(&self.data_dir);
        match ::factory::approve_skill(&store, &ask.key, &ask.review) {
            Ok(true) => self.factory_skill_approved(&ask.key, &ask.review, cx),
            Ok(false) => {
                let changed = format!(
                    "{} changed since it was shown; read it again before approving",
                    ask.review.path.display()
                );
                match after_stale_approval(::factory::skill_to_review(&ask.worktree, &store, &ask.key)) {
                    // Approved as it is now: nothing left to ask.
                    StaleApproval::Retry => {
                        self.factory.skill_asks.remove(run_id);
                    }
                    StaleApproval::Hold(now) => {
                        self.set_error_note(changed);
                        let base = ::factory::approved_fingerprint(&store, &ask.key, &now.source).ok().flatten();
                        let now = skill_ask(&store, &ask.key, &ask.worktree, now, base);
                        self.factory.skill_asks.insert(run_id.to_string(), now);
                    }
                    StaleApproval::Stay => self.set_error_note(changed),
                }
                // The run panes show the card as it now is once the board
                // is read again.
                self.reload_factory_board(cx);
            }
            Err(e) => self.set_error_note(format!("could not approve {}: {e}", ask.review.path.display())),
        }
        cx.notify();
    }

    /// `review`'s skill was just approved for repo `key`: no run of the
    /// repo asks for it any more (one approval covers the repo), not even
    /// from a board read begun before it.
    fn factory_skill_approved(&mut self, key: &str, review: &::factory::SkillReview, cx: &mut App) {
        let approved = (key.to_string(), review.source.clone(), review.fingerprint.clone());
        self.factory
            .skill_asks
            .retain(|_, a| (a.key.as_str(), &a.review.source, &a.review.fingerprint) != (key, &approved.1, &approved.2));
        self.factory.skills_approved.insert(approved);
        self.reload_factory_board(cx);
    }

    fn factory_parked_with(&mut self, run_id: &str, body: Option<&str>, cx: &mut App) {
        self.save_factory_run(run_id, cx);
        self.factory_chain_hold(run_id, cx);
        let (Some(live), Some((task, _))) =
            (self.factory.runs.get(run_id), self.factory_task(run_id))
        else {
            return;
        };
        // The run's ticket hears of a question or an approval due, once.
        let attempt = live.run.attempts.len().saturating_sub(1);
        let event = match &live.run.state {
            RunState::AwaitingApproval { stage } => Some(::linear::Event::Approval { attempt, stage: stage.clone() }),
            // Only that there is one: the question's text stays in the app.
            RunState::NeedsYou { .. } if live.run.is_asking() => Some(::linear::Event::Question { attempt }),
            _ => None,
        };
        let note = match &live.run.state {
            RunState::AwaitingApproval { stage } => {
                format!("‘{task}’: the {stage} stage is ready for your approval.")
            }
            RunState::NeedsYou { stage, question } => {
                format!(
                    "‘{task}’: the {stage} stage needs you. {}",
                    one_line(question)
                )
            }
            // Nothing changed (a step that did not apply).
            _ => return,
        };
        self.set_note(note);
        if let Some(event) = event {
            self.linear_queue(run_id, event);
        }
        match body {
            Some(body) => self.factory_alert_note(run_id, body),
            None => self.factory_alert(run_id, crate::notifier::AgentAlert::NeedsAttention),
        }
    }

    fn factory_failed(&mut self, run_id: &str, cx: &mut Context<Self>) {
        self.save_factory_run(run_id, cx);
        self.factory_chain_hold(run_id, cx);
        self.factory_abort_left_rebase(run_id, cx);
        let (Some(live), Some((task, _))) =
            (self.factory.runs.get(run_id), self.factory_task(run_id))
        else {
            return;
        };
        if !failure_alert(&live.run) {
            return;
        }
        let note = match &live.run.state {
            RunState::Failed { stage, reason } => {
                format!(
                    "‘{task}’: the factory run failed at the {stage} stage: {}",
                    one_line(reason)
                )
            }
            _ => format!(
                "‘{task}’: the factory run failed at the {} stage.",
                run_stage(&live.run)
            ),
        };
        self.set_error_note(note);
        self.factory_alert(run_id, crate::notifier::AgentAlert::NeedsAttention);
    }

    /// Runs loaded failed at a conflict stage ([`Blueprint::conflict_source`]),
    /// or cut short at a catch-up stage that keeps its conflicts, leave no
    /// rebase behind ([`rebase_left_on_load`]): the app may have quit
    /// before aborting the one the stage left, or before the conflict stage
    /// started. Called once, when the workspace is built.
    /// Off the UI thread, take back the agents' folder trust the factory
    /// wrote for worktrees that are gone ([`super::factory_trust::sweep`]):
    /// at start, and after a task is archived or deleted.
    pub(crate) fn factory_sweep_pretrust(&self, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        cx.background_spawn(async move { super::factory_trust::sweep(&data_dir) })
            .detach();
    }

    pub(crate) fn factory_abort_rebases_left_on_load(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken)
            .filter(|l| rebase_left_on_load(&l.blueprint, &l.run))
            .map(|l| l.run.id.clone())
            .collect();
        for id in ids {
            self.factory_abort_rebase(&id, cx);
        }
    }

    /// Run `run_id` just failed or was stopped: a conflict stage that did
    /// (or a catch-up stage refused mid-rebase, [`may_leave_a_rebase`])
    /// leaves the worktree clean, any rebase it left aborted. A job still
    /// running there aborts its own on return.
    fn factory_abort_left_rebase(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let left = self.factory.runs.get(run_id).is_some_and(|l| {
            may_leave_a_rebase(&l.blueprint, &l.run) && !self.factory.worktree_jobs.busy(&l.run.task_id)
        });
        if left {
            self.factory_abort_rebase(run_id, cx);
        }
    }

    /// Abort a rebase left in progress in `run_id`'s worktree
    /// ([`abort_left_rebase`]), off the UI thread, through the worktree's
    /// git link; Restack waits for it.
    fn factory_abort_rebase(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let task_id = live.run.task_id.clone();
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        self.factory.worktree_jobs.begin(&task_id);
        cx.spawn(async move |view, cx| {
            let dir = cwd.clone();
            let aborted = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &dir, git_config)?;
                    link.guard(|| abort_left_rebase(&GitWorktrees::new(linked(&link, hardened)), &dir))
                })
                .await;
            match aborted {
                Ok(true) => log::info!("aborted the rebase left in {}", cwd.display()),
                Ok(false) => {}
                Err(e) => log::warn!("could not abort the rebase in {}: {e}", cwd.display()),
            }
            view.update(cx, |ws, cx| {
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A native notification about `run_id`, pointing at its current tab.
    fn factory_alert(&self, run_id: &str, alert: crate::notifier::AgentAlert) {
        let (Some(live), Some(kind)) = (
            self.factory.runs.get(run_id),
            self.factory_stage_agent(run_id),
        ) else {
            return;
        };
        let (worktree, repo, id) = self.alert_target(&live.cwd);
        let tab_id = live.run.current().and_then(|a| a.tab_id);
        let nav = super::state::alert_nav_id(&id, &kind, tab_id);
        crate::notifier::notify_agent(
            &agent_display(&kind),
            &worktree,
            &repo,
            &nav,
            alert,
            &self.prefs.notify_sound,
        );
    }

    /// A "needs your attention" notification about `run_id` whose body is
    /// `note`, pointing at its current tab.
    fn factory_alert_note(&self, run_id: &str, note: &str) {
        let (Some(live), Some(kind)) = (
            self.factory.runs.get(run_id),
            self.factory_stage_agent(run_id),
        ) else {
            return;
        };
        let (worktree, repo, id) = self.alert_target(&live.cwd);
        let tab_id = live.run.current().and_then(|a| a.tab_id);
        let nav = super::state::alert_nav_id(&id, &kind, tab_id);
        crate::notifier::notify_agent_note(
            &agent_display(&kind),
            &worktree,
            &repo,
            &nav,
            crate::notifier::AgentAlert::NeedsAttention,
            note,
            &self.prefs.notify_sound,
        );
    }

    /// The task member `run_id` started on (its branch is the one pushed).
    fn factory_member(&self, run_id: &str) -> Option<&worktrees::TaskMember> {
        let live = self.factory.runs.get(run_id)?;
        let task = self.task_store.get(&live.run.task_id)?;
        member_for_key(&task.members, &live.member_key)
    }

    /// The pane key of the member run `run_id` (of task `task_id`) started
    /// on: a live run's own, else the task's first member's, as a load
    /// adopts it. `None` when the task or its members are gone.
    pub(crate) fn factory_run_member_key(&self, run_id: &str, task_id: &str) -> Option<String> {
        if let Some(live) = self.factory.runs.get(run_id) {
            return Some(live.member_key.clone());
        }
        let member = self.task_store.get(task_id)?.members.first()?;
        Some(a2a_broker::task_member_pane_key(task_id, &member.worktree_id))
    }

    /// The repository root of the member `run_id` started on.
    /// Whether `run_id`'s own git jobs run [`DeadlineRunner::hardened`]:
    /// those of an `unattended` workflow's run, which nobody watches.
    fn factory_hardened(&self, run_id: &str) -> bool {
        self.factory
            .runs
            .get(run_id)
            .is_some_and(|l| l.blueprint.permissions == ::factory::Permissions::Unattended)
    }

    /// `run_id`'s record of its worktree's own git config, which its jobs'
    /// git is checked against ([`expect_link`]).
    fn factory_git_config(&self, run_id: &str) -> Option<String> {
        self.factory.runs.get(run_id).and_then(|l| l.run.git_config.clone())
    }

    /// A new run `run_id` records its worktree's own git config
    /// ([`current_git_config`], read off the UI thread) before `step`, its
    /// first, is done: its stages and jobs are all checked against it.
    /// Meanwhile nothing launches, and the tick starts no CI watch (the
    /// attempt reads as being prepared). A config that can't be read fails
    /// the run with the note; a run that moved meanwhile (Stop) is left as
    /// it is.
    fn factory_record_then_start(&mut self, run_id: &str, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let repo_root = self.factory_repo_root(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let attempts = live.run.attempts.len();
        let state = live.run.state.clone();
        live.preparing = Some(attempts);
        let cwd = live.cwd.clone();
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let read = cx
                .background_spawn(async move { current_git_config(repo_root.as_deref(), &cwd) })
                .await;
            view.update_in(cx, |ws, window, cx| {
                let Some(live) = ws.factory.runs.get_mut(&run_id) else {
                    return;
                };
                if live.preparing == Some(attempts) {
                    live.preparing = None;
                }
                if !live.held() || live.run.attempts.len() != attempts || live.run.state != state {
                    return;
                }
                match read {
                    Ok(config) => {
                        live.run.git_config = Some(config);
                        ws.save_factory_run(&run_id, cx);
                        ws.apply_factory_step(&run_id, step, window, cx);
                    }
                    Err(note) => ws.fail_factory_run(&run_id, &note, window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn factory_repo_root(&self, run_id: &str) -> Option<PathBuf> {
        let member = self.factory_member(run_id)?;
        self.data
            .repos
            .iter()
            .find(|r| r.name == member.repo)
            .map(|r| r.repo_root.clone())
    }

    /// The draft PR `run_id` would open (see [`handoff_request`]); an item's
    /// is based on the branch below it and says where it sits in the stack
    /// ([`stack_pr`]). A run that verified carries its proof
    /// ([`PrProof::of`], checked in its worktree), and the same request with
    /// nothing attached, for a GitHub CLI that can't attach.
    fn factory_pr_request(&self, run_id: &str) -> Result<Option<PrPlan>, String> {
        let Some(live) = self.factory.runs.get(run_id) else {
            return Ok(None);
        };
        let member = self.factory_member(run_id);
        let proof = PrProof::of(&live.run, &live.blueprint, &live.cwd);
        let part = self.factory_item_part(run_id);
        let tasks_root = self.data_dir.join("tasks");
        let issue = worktrees::read_task_github(&tasks_root, &live.task_slug);
        let linear = worktrees::read_task_linear(&tasks_root, &live.task_slug).is_some();
        let closes = closes_for(part.as_ref().map(|(p, _)| p), linear, issue.as_ref());
        let build = |proof: Option<&PrProof>| -> Result<Option<forge::CreatePrRequest>, String> {
            let req = handoff_request_with(&live.run, member, proof)?;
            Ok(match (req, &part) {
                (Some(req), Some((part, base))) => Some(stack_pr(req, part, base.clone())),
                (Some(req), None) => Some(match closes {
                    Some(issue) => with_closes(req, issue),
                    None => req,
                }),
                (None, _) => None,
            })
        };
        pr_plan(proof, build)
    }

    /// Where item run `run_id` sits in its stack, for its PR, and the base
    /// its PR goes on; `None` for a run that is not an item.
    fn factory_item_part(&self, run_id: &str) -> Option<(ItemPart, Option<String>)> {
        let live = self.factory.runs.get(run_id)?;
        let m = self.factory_member(run_id)?;
        let (k, idea_id) = (live.run.item?, live.run.parent.as_deref()?);
        let idea = self.factory.runs.get(idea_id).map(|l| &l.run);
        let items = self.factory_chain_items(idea_id);
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let part = ItemPart {
            k,
            n: chain_size(idea, items.len()),
            idea: idea_name(&task, live.run.idea_request.as_deref()),
            below: items
                .iter()
                .find(|r| r.item == Some(k - 1))
                .and_then(run_pr_url),
            plan_path: idea.and_then(plan_path),
        };
        Some((part, item_pr_base(&m.branch, k)))
    }

    /// Whether task `task_id`'s chain is building ([`chain_building`]): the
    /// Push button leaves its branches to the factory meanwhile.
    pub(crate) fn factory_task_building(&self, task_id: &str) -> bool {
        let runs: Vec<&Run> = self.factory.runs.values().map(|l| &l.run).collect();
        chain_building(&runs, task_id)
    }

    /// The item runs of idea `idea` loaded here, in plan order (copies).
    fn factory_chain_items(&self, idea: &str) -> Vec<Run> {
        let mut items: Vec<Run> = self
            .factory
            .runs
            .values()
            .filter(|l| l.run.parent.as_deref() == Some(idea))
            .map(|l| l.run.clone())
            .collect();
        items.sort_by_key(|r| r.item);
        items
    }

    /// Put back `items` (from [`Self::factory_chain_items`], changed by a
    /// chain rule) and save each one that changed and that this instance
    /// drives.
    fn factory_put_chain_items(&mut self, items: Vec<Run>, cx: &mut App) {
        for item in items {
            let id = item.id.clone();
            let Some(live) = self.factory.runs.get_mut(&id).filter(|l| l.held()) else {
                continue;
            };
            if live.run == item {
                continue;
            }
            live.run = item;
            self.save_factory_run(&id, cx);
        }
    }

    /// A `deliver` stage (Request to PR's `handoff`): a run with nothing to
    /// open (an answer or an unclear request) just ends, its answer shown; a
    /// PR an `open_pr` stage opened is marked ready after a green watch, or
    /// else left a draft; with no PR yet, the task's branch is pushed and a
    /// draft PR opened from the implement stage's title and body.
    /// The worktree's commit is read first, off the UI thread: a PR is
    /// marked ready only for the commit CI passed on.
    fn run_factory_deliver(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        // The branch's change is read only where the hold rule can verify
        // again: a workflow with a verify stage and a PR opened mid-run.
        let bp = &live.blueprint;
        let verifies = bp.verify_stage().is_some()
            && bp.stages.values().any(|s| s.does == Some(ForemanJob::OpenPr));
        let base = live.run.base.clone();
        // The open PR's files are read only where it could be marked ready.
        let pr = open_pr_url(&live.run, &live.blueprint);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            // Outer: the worktree's git link; inner: the reads themselves.
            let read = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    let runner = linked(&link, hardened);
                    deliver_reads(&link, &runner, &cwd, verifies, base.as_deref(), pr.as_deref())
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Stopped or marked done meanwhile: nothing is pushed.
                if ws
                    .factory
                    .runs
                    .get(&run_id)
                    .is_some_and(|l| deliver_goes_on(&l.run, attempts))
                {
                    let (head, change, workflows) = match read {
                        Ok(read) => read,
                        Err(note) => return ws.fail_factory_run(&run_id, &note, window, cx),
                    };
                    let head = head
                        .inspect_err(|e| log::warn!("factory deliver: {e}"))
                        .ok();
                    let change = change
                        .and_then(|c| c.inspect_err(|e| log::warn!("factory deliver: {e}")).ok());
                    ws.factory_deliver(&run_id, head.as_deref(), change.as_deref(), workflows, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// [`Self::run_factory_deliver`] once the worktree's commit `head` and,
    /// for a workflow with a verify stage, the branch's `change` are read,
    /// and for an open PR whether it changes CI `workflows` (`None`: not
    /// read).
    fn factory_deliver(
        &mut self,
        run_id: &str,
        head: Option<&str>,
        change: Option<&str>,
        workflows: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let plan = deliver_plan(&live.run, &live.blueprint, head, change, workflows);
        let no_pr = no_pr_note(&live.run, &task);
        let cwd = live.cwd.clone();
        match plan {
            DeliverPlan::Reverify => {
                let url = open_pr_url(&live.run, &live.blueprint).unwrap_or_default();
                let now = super::now_stamp();
                let Some(live) = self.factory.runs.get_mut(run_id) else {
                    return;
                };
                match reverify_or_hold(&mut live.run, &live.blueprint, &now) {
                    Ok(step) => {
                        self.set_note(format!("‘{task}’: the branch changed after verify; verifying again."));
                        self.save_factory_run(run_id, cx);
                        self.apply_factory_step(run_id, step, window, cx);
                    }
                    Err(reason) => self.factory_hold(run_id, &url, reason, window, cx),
                }
            }
            DeliverPlan::Hold { url, reason } => self.factory_hold(run_id, &url, reason, window, cx),
            DeliverPlan::NoPr => {
                if let Some(note) = no_pr {
                    self.set_note(note);
                }
                self.finish_factory_handoff(run_id, Ok(None), window, cx);
            }
            DeliverPlan::OpenDraft => match self.factory_pr_request(run_id) {
                Ok(Some(plan)) => self.push_and_open_pr(run_id, plan, window, cx),
                other => self.finish_factory_handoff(run_id, other.map(|_| None), window, cx),
            },
            DeliverPlan::LeaveDraft { url, note } => {
                self.set_note(format!("‘{task}’: {note}: {url}"));
                let mut outputs = pr_outputs(Some(url.as_str()), false);
                outputs.insert("note".to_string(), serde_json::json!(note));
                self.finish_factory_job(run_id, None, Ok(outputs), window, cx);
            }
            DeliverPlan::MarkReady(url) => {
                let attempts = live.run.attempts.len();
                // Only the commit CI passed on is marked ready (`deliver_plan`
                // gives this plan only with one).
                let green = last_green_commit(&live.run, &live.blueprint).flatten().unwrap_or_default();
                let repo_root = self.factory_repo_root(run_id);
                let job = ReadyJob {
                    repo_root: repo_root.clone(),
                    git_config: self.factory_git_config(run_id),
                    hardened: self.factory_hardened(run_id),
                    green: Some(green),
                };
                let run_id = run_id.to_string();
                cx.spawn_in(window, async move |view, cx| {
                    let ready_url = url.clone();
                    let result = cx
                        .background_spawn(async move { mark_pr_ready(job, &cwd, &ready_url) })
                        .await;
                    view.update_in(cx, |ws, window, cx| {
                        if result.is_ok()
                            && let Some(root) = &repo_root
                        {
                            ws.refresh_forge_repo(root);
                        }
                        if !ws.factory_on_attempts(&run_id, attempts) {
                            return;
                        }
                        let result = result.map(|()| {
                            ws.set_note(format!("‘{task}’: PR marked ready for review: {url}"));
                            ws.linear_queue(&run_id, ::linear::Event::PrReady(url.clone()));
                            pr_outputs(Some(url.as_str()), true)
                        });
                        ws.finish_factory_job(&run_id, None, result, window, cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// Hold `run_id` at its handoff for `reason`, its PR `url` left a
    /// draft: the handoff attempt records the PR first ([`::factory::Run::hold`]
    /// keeps it), the run completes held, and the owner is told as for a
    /// run that needs them, with the reason. Being completed, its idea's
    /// chain goes on past it, and its slot is free.
    fn factory_hold(
        &mut self,
        run_id: &str,
        url: &str,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if hold_at_handoff(&mut live.run, url, reason, &now) != Step::Finish {
            self.save_factory_run(run_id, cx);
            return;
        }
        self.save_factory_run(run_id, cx);
        self.factory_alert_note(run_id, reason);
        self.factory_chain_finished(run_id, cx);
        // After the chain's own note ("every item … is built"): the hold is
        // the news.
        self.set_note(format!("‘{task}’: {reason}; the PR stays a draft: {url}"));
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// A held run's **Mark ready**: off the UI thread, take its PR out of
    /// draft with gh; then its handoff records it ready, noting it was you
    /// ([`mark_held_ready`]), and the hold is cleared. A failure leaves the
    /// run held, with the note why.
    pub(crate) fn factory_mark_held_ready(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) || !self.factory_actionable(run_id, cx) {
            return;
        }
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let Some(live) = self
            .factory
            .runs
            .get(run_id)
            .filter(|l| l.held() && l.run.state == RunState::Completed && l.run.held.is_some())
        else {
            return;
        };
        let Some(url) = factory_board::pr_url(Some(&live.blueprint), &live.run) else {
            self.set_error_note(format!("‘{task}’: the run recorded no PR to mark ready"));
            cx.notify();
            return;
        };
        let cwd = live.cwd.clone();
        let repo_root = self.factory_repo_root(run_id);
        // The owner's own call on a held PR: no head to wait for.
        let job = ReadyJob {
            repo_root: repo_root.clone(),
            git_config: self.factory_git_config(run_id),
            hardened: self.factory_hardened(run_id),
            green: None,
        };
        let run_id = run_id.to_string();
        // Until gh returns, Mark ready, Dismiss and Retry wait (and show so).
        self.factory.marking_ready.insert(run_id.clone());
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let ready_url = url.clone();
            let result = cx
                .background_spawn(async move { mark_pr_ready(job, &cwd, &ready_url) })
                .await;
            view.update_in(cx, |ws, _, cx| {
                ws.factory.marking_ready.remove(&run_id);
                match result {
                    Ok(()) => {
                        if let Some(root) = &repo_root {
                            ws.refresh_forge_repo(root);
                        }
                        let marked = ws
                            .factory
                            .runs
                            .get_mut(&run_id)
                            .filter(|l| l.held())
                            .is_some_and(|l| mark_held_ready(&mut l.run, &l.blueprint));
                        if marked {
                            ws.save_factory_run(&run_id, cx);
                            ws.linear_queue(&run_id, ::linear::Event::PrReady(url.clone()));
                            ws.set_note(format!("‘{task}’: PR {MARKED_READY_NOTE}: {url}"));
                        } else {
                            ws.set_note(format!(
                                "‘{task}’: the PR was marked ready, but the run had moved on and was left as it is: {url}"
                            ));
                        }
                    }
                    Err(note) => ws.set_error_note(format!("‘{task}’: could not mark the PR ready: {note}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A held run's **Dismiss**: the hold is cleared and its PR stays the
    /// draft it is.
    pub(crate) fn factory_dismiss_held(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) || !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(live) = self
            .factory
            .runs
            .get_mut(run_id)
            .filter(|l| l.held() && l.run.held.is_some())
        else {
            return;
        };
        live.run.release_hold();
        self.save_factory_run(run_id, cx);
        cx.notify();
    }

    /// Whether a **Mark ready** of held run `run_id` has not returned yet:
    /// its held actions wait for it.
    pub(crate) fn factory_marking_ready(&self, run_id: &str) -> bool {
        self.factory.marking_ready.contains(run_id)
    }

    /// The verify record's **Discard skill**: move the skill kept for repo
    /// `key` aside ([`::factory::discard_skill`]), so the next verify run
    /// drafts it again.
    pub(crate) fn factory_discard_skill(&mut self, key: &str, cx: &mut Context<Self>) {
        let deleted = skill_deleted_dir(&self.data_dir);
        match ::factory::discard_skill(&skill_store(&self.data_dir), key, &deleted) {
            Ok(()) => self.set_note(format!(
                "The kept verification skill was moved to {}; the next verify run drafts it again.",
                deleted.display()
            )),
            Err(e) => self.set_error_note(format!("Could not discard the verification skill: {e}")),
        }
        cx.notify();
    }

    /// Why held run `run`'s **Retry** waits ([`held_retry_blocked`]), over
    /// its task's runs: those loaded here as they are now, the rest as the
    /// board read them.
    pub(crate) fn factory_held_retry_blocked(&self, run: &Run) -> Option<&'static str> {
        let mut runs: Vec<&Run> = self
            .factory
            .runs
            .values()
            .map(|l| &l.run)
            .filter(|r| r.task_id == run.task_id)
            .collect();
        runs.extend(
            self.factory_board
                .iter()
                .filter(|e| e.task_id == run.task_id && !self.factory.runs.contains_key(&e.run.id))
                .map(|e| &e.run),
        );
        held_retry_blocked(&runs, run)
    }

    /// A held run's **Retry**: the hold is cleared and its verify stage
    /// runs again ([`::factory::Run::retry_held`]), through the queue like
    /// any launch. Refused, with the note why, for an item while another
    /// run of its idea builds.
    pub(crate) fn factory_retry_held(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) || !self.factory_actionable(run_id, cx) {
            return;
        }
        // A run a later run replaced is not verified again (no Retry is
        // offered for it either).
        let offered = self
            .factory_board
            .iter()
            .find(|e| e.run.id == run_id)
            .is_some_and(factory_board::held_retry_offered);
        if !offered {
            return;
        }
        let blocked = self
            .factory
            .runs
            .get(run_id)
            .and_then(|l| self.factory_held_retry_blocked(&l.run));
        if let Some(why) = blocked {
            let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
            self.set_error_note(format!("‘{task}’: {why}"));
            cx.notify();
            return;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let step = live.run.retry_held(&live.blueprint, &now);
        if step == Step::Park {
            return;
        }
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// An `open_pr` stage: push the task's branch and open a draft PR, or
    /// take the one already open for it.
    fn run_factory_open_pr(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.factory_pr_request(run_id) {
            Ok(Some(plan)) => self.push_and_open_pr(run_id, plan, window, cx),
            Ok(None) => self.finish_factory_handoff(
                run_id,
                Err("no stage gave a PR title and body to open the PR with".to_string()),
                window,
                cx,
            ),
            Err(reason) => self.finish_factory_handoff(run_id, Err(reason), window, cx),
        }
    }

    /// Push the task's branch and open `plan`'s draft PR (or take the one
    /// already open, updating a verified run's proof on it), off the UI
    /// thread; the stage ends with the PR's url and what proof reached it.
    fn push_and_open_pr(
        &mut self,
        run_id: &str,
        plan: PrPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        let task_id = live.run.task_id.clone();
        // The push reads the worktree's HEAD: until it returns, the worktree
        // stays this run's, and a chain's next item (or a Restack) waits
        // ([`queued_waits_on_jobs`]), even should the run end meanwhile.
        self.factory.worktree_jobs.begin(&task_id);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        let link_root = repo_root.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let link = expect_link(link_root.as_deref(), &cwd, git_config)?;
                    link.guard(|| {
                        let runner = linked(&link, hardened);
                        push_and_open(&runner, runner.inner(), &cwd, &plan.req, plan.proof.as_ref())
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Returned, whatever became of the run.
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
                if let (true, Some(root)) = (result.is_ok(), &repo_root) {
                    ws.refresh_forge_repo(root);
                }
                // Stopped and retried meanwhile: the new attempt has its own
                // push, and this result must not end a later stage.
                if !ws.factory_on_attempts(&run_id, attempts) {
                    return;
                }
                ws.finish_factory_handoff(&run_id, result.map(Some), window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Record a PR stage's outcome: the PR's url (with what proof reached
    /// it, for a run that verified), no outputs for a run with no PR, or
    /// the error text.
    fn finish_factory_handoff(
        &mut self,
        run_id: &str,
        outcome: Result<Option<Delivered>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stopped = self
            .factory
            .runs
            .get(run_id)
            .is_some_and(|l| l.run.is_stopped());
        if let Ok(Some(done)) = &outcome {
            self.linear_queue(run_id, ::linear::Event::PrOpened(done.url.clone()));
        }
        if let (Ok(Some(done)), Some((task, _))) = (&outcome, self.factory_task(run_id)) {
            let note = handoff_note(&task, &done.url, stopped);
            self.set_note(match done.proof.as_ref().and_then(ProofReport::note) {
                Some(more) => format!("{note}; {more}"),
                None => note,
            });
        }
        let result = outcome.map(|done| done.map(|d| delivered_outputs(&d)).unwrap_or_default());
        self.finish_factory_job(run_id, None, result, window, cx);
    }

    /// End `run_id`'s running foreman stage: Done with `outcome` (the route
    /// it picks) and these outputs, or failed for the error text.
    fn finish_factory_job(
        &mut self,
        run_id: &str,
        outcome: Option<&str>,
        result: Result<BTreeMap<String, serde_json::Value>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let step = match result {
            Ok(outputs) => live.run.foreman_done(&live.blueprint, outcome, outputs, &now),
            Err(reason) => foreman_fail(&mut live.run, &live.cwd, &reason, &now),
        };
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// A `sync_base` stage: fetch, then rebase the run's branch onto its
    /// base ([`base_ref`]: the item below's branch, else
    /// `<remote>/<default>`), off the UI thread. A conflict, when the run's
    /// workflow routes one on ([`Blueprint::conflict_route`]), is left
    /// stopped and ends the stage on that route; otherwise it fails the run
    /// with the files, the rebase aborted.
    fn run_factory_sync_base(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task_branch) = self.factory_member(run_id).map(|m| m.branch.clone()) else {
            return self.fail_factory_run(run_id, "the task's worktree is gone", window, cx);
        };
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        // The run's own copy of the workflow decides, not the built-in.
        let keep_conflict = matches!(
            &live.run.state,
            RunState::Running { stage } if live.blueprint.conflict_route(stage).is_some()
        );
        let cwd = live.cwd.clone();
        let item = live.run.item;
        // A task branch already pushed is not rewritten, nor an item's
        // whose PR is open; an item's own branch otherwise catches up, an
        // item above item 1 replaying only its own commits.
        let published = sync_published(&live.run, &live.blueprint, &task_branch);
        let attempts = live.run.attempts.len();
        let task_id = live.run.task_id.clone();
        // The cut point as the job starts: the one it replays from, and the
        // one it may replace (R31).
        let old_cut = live.run.cut_from.clone();
        let read_cut = old_cut.clone();
        self.factory.worktree_jobs.begin(&task_id);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    link.guard(|| {
                        let git = GitWorktrees::new(linked(&link, hardened));
                        let (remote, default_ref) = default_base(&git, &cwd)
                            .ok_or_else(|| "the repository has no remote to fetch from".to_string())?;
                        let onto = base_ref(item, &task_branch, &default_ref);
                        let cut = sync_cut(item, old_cut.as_deref(), &onto);
                        let net = DeadlineRunner::new().hardened(hardened).linked(link.clone());
                        let (synced, at) = sync_base(
                            &git,
                            &net,
                            &cwd,
                            &remote,
                            &onto,
                            published.as_deref(),
                            cut,
                            keep_conflict,
                        )?;
                        // An item now sits on its base: its new cut point (R29).
                        let cut = item.and_then(|_| synced_cut(&git, &cwd, old_cut.as_deref(), &synced, at));
                        Ok((synced.outputs(&onto), synced.outcome(), cut))
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Returned, whatever became of the run: Restack may run.
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
                // The branch moved whatever became of the stage: its cut
                // point is kept (R29, R31).
                if let Ok((_, _, Some(cut))) = &result {
                    ws.factory_keep_cut(&run_id, read_cut.as_deref(), cut, cx);
                }
                let outcome = result.as_ref().ok().and_then(|(_, outcome, _)| *outcome);
                // Stopped while the job ran (its Stop skipped the cleanup,
                // the job being busy): the conflict it left stopped is no
                // stage's to resolve.
                let on_attempts = ws.factory_on_attempts(&run_id, attempts);
                if ws
                    .factory
                    .runs
                    .get(&run_id)
                    .is_some_and(|l| kept_conflict_orphaned(&l.run, outcome, on_attempts))
                {
                    ws.factory_abort_rebase(&run_id, cx);
                } else if on_attempts {
                    let result = result.map(|(outputs, _, _)| outputs);
                    ws.finish_factory_job(&run_id, outcome, result, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether a Restack is rebasing task `task_id`'s worktree.
    pub(crate) fn factory_restacking(&self, task_id: &str) -> bool {
        self.factory.restacking.contains(task_id)
    }

    /// Why Restack cannot run on task `task_id` (slug `task_slug`) now
    /// ([`factory_board::restack_blocked`]): a run of it is running, here
    /// or on the board; an app job on its worktree has not returned; or a
    /// stalled or limited run's agent still has its tab open, and may
    /// start again at any moment ([`restack_waits_on`]). The Restack button
    /// and [`Self::factory_restack`] both ask this.
    pub(crate) fn factory_restack_blocked(&self, task_id: &str, task_slug: &str) -> Option<&'static str> {
        let runs = || self.factory.runs.values().filter(|l| l.run.task_id == task_id);
        if runs().any(|l| matches!(l.run.state, RunState::Running { .. })) {
            return Some(factory_board::RESTACK_BUSY_TIP);
        }
        // That run's Retry comes first: the owner was told to check the
        // config, and Restack would run git in it.
        if runs().any(|l| l.run.stopped_for_git_config()) {
            return Some(factory_board::RESTACK_CONFIG_TIP);
        }
        let waiting_open = runs().any(|l| {
            let tab = l.run.current().and_then(|a| a.tab_id);
            restack_waits_on(&l.run, tab.is_some_and(|tab| self.factory_tab_open(&l.member_key, tab)))
        });
        let busy = self.factory.worktree_jobs.busy(task_id) || waiting_open;
        factory_board::restack_blocked(&self.factory_board, task_slug, busy)
    }

    /// **Restack** on an idea of task `task_id`: rebase its items (`items`:
    /// each one's number and the PR its run opened) onto the ones below,
    /// in its worktree, off the UI thread ([`restack`]), and say what
    /// happened. Refused while a run of the task is running or a Restack
    /// already is; meanwhile none of the task's runs launches (each waits
    /// in line), and they start once it is done.
    pub(crate) fn factory_restack(
        &mut self,
        task_id: &str,
        items: Vec<(u32, Option<String>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        let Some(member) = task.members.first().filter(|_| task.members.len() == 1) else {
            return;
        };
        // Checked again here, not only when the button was drawn.
        let blocked = self.factory_restack_blocked(&task.id, &task.slug);
        if let Some(why) = blocked.or_else(|| {
            (!self.factory.restacking.insert(task.id.clone())).then_some(factory_board::RESTACK_BUSY_TIP)
        }) {
            self.set_error_note(format!("‘{}’: {why}", task.name));
            cx.notify();
            return;
        }
        cx.notify();
        let (dir, branch, task_id, name, slug) = (
            member.path.clone(),
            member.branch.clone(),
            task.id.clone(),
            task.name.clone(),
            task.slug.clone(),
        );
        let repo_root = self
            .data
            .repos
            .iter()
            .find(|r| r.name == member.repo)
            .map(|r| r.repo_root.clone());
        // What the task's runs recorded of the worktree's own git config
        // (the live run's, else the board's), and whether its workflow is
        // unattended: Restack's git runs under both.
        let (records, hardened) = self.factory_restack_guard(&task.id, &items);
        // Each item's run, and its cut point as of now: the live run's,
        // else the board's.
        let ids: Vec<(u32, String)> = items.iter().map(|(k, _, id)| (*k, id.clone())).collect();
        let items: Vec<RestackItem> = items
            .into_iter()
            .map(|(k, pr_url, id)| {
                let cut_from = match self.factory.runs.get(&id) {
                    Some(live) => live.run.cut_from.clone(),
                    None => self
                        .factory_board
                        .iter()
                        .find(|e| e.run.id == id)
                        .and_then(|e| e.run.cut_from.clone()),
                };
                RestackItem { k, pr_url, cut_from }
            })
            .collect();
        cx.spawn_in(window, async move |view, cx| {
            // Each network command is killed at its deadline, so this
            // returns, and only then are the task's runs let go: nothing of
            // it can touch the worktree after.
            let done = cx
                .background_spawn(async move {
                    let link = restack_link(repo_root.as_deref(), &dir, &records)?;
                    link.guard(|| {
                        let git = GitWorktrees::new(linked(&link, hardened));
                        let net = DeadlineRunner::new().hardened(hardened).linked(link.clone());
                        let forge = GhCli::with_runner(net.clone());
                        restack(&git, &net, &forge, &dir, &branch, &items)
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                let (note, failed) = restack_ended(&mut ws.factory.restacking, &task_id, &name, &done);
                ws.set_note_as(note, failed);
                for (id, cut) in restack_cut_updates(&ids, &done) {
                    ws.factory_set_cut_from(&slug, &id, cut, cx);
                }
                ws.reload_factory_board(cx);
                ws.factory_drain_queue(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// For a Restack of task `task_id`'s `items` (their run ids last): the
    /// records of the worktree's own git config its runs keep (each run's
    /// as loaded here, else as the board read it; the idea's and the
    /// items'), and whether any of them follows an `unattended` workflow.
    fn factory_restack_guard(&self, task_id: &str, items: &[(u32, Option<String>, String)]) -> (Vec<String>, bool) {
        let ids: Vec<&str> = items.iter().map(|(_, _, id)| id.as_str()).collect();
        let parents: Vec<String> = ids
            .iter()
            .filter_map(|id| match self.factory.runs.get(*id) {
                Some(live) => live.run.parent.clone(),
                None => self.factory_board.iter().find(|e| e.run.id == *id).and_then(|e| e.run.parent.clone()),
            })
            .collect();
        let wanted = |id: &str| ids.contains(&id) || parents.iter().any(|p| p == id);
        let mut records: Vec<String> = Vec::new();
        let mut hardened = false;
        let mut seen: Vec<&str> = Vec::new();
        for live in self.factory.runs.values().filter(|l| l.run.task_id == task_id && wanted(&l.run.id)) {
            seen.push(&live.run.id);
            records.extend(live.run.git_config.clone());
            hardened |= live.blueprint.permissions == ::factory::Permissions::Unattended;
        }
        for e in self.factory_board.iter().filter(|e| e.task_id == task_id && wanted(&e.run.id)) {
            if seen.contains(&e.run.id.as_str()) {
                continue;
            }
            records.extend(e.run.git_config.clone());
            if let factory_board::EntryWorkflow::Own(bp) = &e.workflow {
                hardened |= bp.permissions == ::factory::Permissions::Unattended;
            }
        }
        records.sort();
        records.dedup();
        (records, hardened)
    }

    /// Keep `cut` as loaded item run `run_id`'s cut point, saved, while
    /// this instance drives it, and while its cut point is still `was`, the
    /// one the job that found `cut` read (and checked `cut` against, R31):
    /// a cut point set since is newer.
    fn factory_keep_cut(&mut self, run_id: &str, was: Option<&str>, cut: &str, cx: &mut App) {
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        if live.run.item.is_none()
            || live.run.cut_from.as_deref() == Some(cut)
            || live.run.cut_from.as_deref() != was
        {
            return;
        }
        live.run.cut_from = Some(cut.to_string());
        self.save_factory_run(run_id, cx);
    }

    /// Set item run `run_id`'s (of task `slug`) cut point to `cut` and save
    /// it: the loaded run while this instance drives it, else its file
    /// (a built idea's items are not loaded), unless another instance
    /// holds it.
    fn factory_set_cut_from(&mut self, slug: &str, run_id: &str, cut: String, cx: &mut App) {
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if !live.held() {
                log::warn!("factory run {run_id} is driven elsewhere; its cut point is not kept");
                return;
            }
            if live.run.cut_from.as_deref() != Some(cut.as_str()) {
                live.run.cut_from = Some(cut);
                self.save_factory_run(run_id, cx);
            }
            return;
        }
        let dir = ::factory::runs_dir(&self.data_dir.join("tasks"), slug);
        if !lease_free(&dir, run_id) {
            log::warn!("factory run {run_id} is driven elsewhere; its cut point is not kept");
            return;
        }
        let Some(mut run) = ::factory::load_runs(&dir).into_iter().find(|r| r.id == run_id) else {
            return;
        };
        run.cut_from = Some(cut);
        if let Err(e) = ::factory::save_run(&dir, &run) {
            log::warn!("could not save factory run {run_id}: {e}");
        }
    }

    /// A `watch_ci` stage: push the task's branch (a no-op when the remote
    /// is current) and note the pushed commit, then poll the checks on that
    /// commit of the PR the `open_pr` stage opened, now and every
    /// [`CI_POLL`] (each read given [`CI_READ_TIMEOUT`]), until
    /// [`ci_decision`] calls them green or red or stops the run. The
    /// watcher ends as soon as the run leaves this attempt (Stop, Retry), so
    /// a late poll never lands on a later stage.
    fn run_factory_watch_ci(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.factory_member(run_id).and_then(|m| {
            let live = self.factory.runs.get(run_id)?;
            Some(run_branch(&live.run, &m.branch))
        });
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let attempt = live.run.attempts.len();
        live.watching = Some(attempt);
        live.ci_watch = None;
        let pr_url = open_pr_url(&live.run, &live.blueprint);
        let cwd = live.cwd.clone();
        let item = live.run.item;
        let (pr_url, branch) = match (pr_url, branch) {
            (Some(url), Some(branch)) => (url, branch),
            (None, _) => return self.fail_factory_run(run_id, "no PR is open to watch", window, cx),
            (_, None) => {
                return self.fail_factory_run(run_id, "the task's worktree is gone", window, cx);
            }
        };
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let push_cwd = cwd.clone();
            let read_url = pr_url.clone();
            // Whether the repo has CI, and its default branch (which an
            // item's PR is not stacked on), are read once, with the push.
            // The link found here guards every read of the watch.
            let start = cx
                .background_spawn(async move {
                    let link = match expect_link(repo_root.as_deref(), &push_cwd, git_config) {
                        Ok(link) => link,
                        Err(note) => return WatchStart::Failed(note),
                    };
                    let runner = linked(&link, hardened);
                    let push = |r: &Linked<DeadlineRunner>| push_for_watch(r, r.inner(), &push_cwd, &branch);
                    watch_start(link.clone(), runner.clone(), &push_cwd, &read_url, push)
                })
                .await;
            let (pushed, has_workflows, default, link) = match start {
                WatchStart::Pushed { commit, has_workflows, default, link } => {
                    (commit, has_workflows, default, link)
                }
                WatchStart::Merged => {
                    view.update_in(cx, |ws, window, cx| {
                        ws.factory_ci_merged(&run_id, attempt, None, Vec::new(), window, cx)
                    })
                    .ok();
                    return;
                }
                WatchStart::Failed(note) => {
                    view.update_in(cx, |ws, window, cx| {
                        ws.factory_ci_pushed(&run_id, attempt, Err(note), window, cx)
                    })
                    .ok();
                    return;
                }
            };
            let started = view
                .update_in(cx, |ws, window, cx| {
                    ws.factory_ci_pushed(&run_id, attempt, Ok(pushed), window, cx)
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            // The read in flight and how long after the push it started. A
            // read that has not answered in time counts as a failed one, and
            // is waited on again at the next wake rather than started anew,
            // so a hung `gh` holds one thread, not one per poll.
            let mut reading = None;
            // The PR's base as last read: whether it is stacked follows it.
            let mut base: Option<String> = None;
            while let Some((pushed, pushed_at, dir)) = view
                .update(cx, |ws, _| ws.factory_ci_target(&run_id, attempt))
                .ok()
                .flatten()
            {
                let (read, since) = reading.take().unwrap_or_else(|| {
                    let (cwd, pr_url, link) = (cwd.clone(), pr_url.clone(), link.clone());
                    let read = cx.background_spawn(async move {
                        ci_poll_read(&link, linked(&link, hardened), &cwd, &pr_url)
                    });
                    (read, pushed_at.elapsed())
                });
                let timer = cx.background_executor().timer(CI_READ_TIMEOUT);
                // The deadline is judged on every wake, whether the read
                // answered or not.
                let (decision, checks) = match futures::future::select(read, timer).await {
                    Either::Left((answer, _)) => {
                        if let Ok(Ok(Some(seen))) = &answer {
                            base = Some(seen.base.clone());
                        }
                        ci_poll_decision(Some(answer), &pushed, since, has_workflows)
                    }
                    Either::Right(((), read)) => {
                        reading = Some((read, since));
                        ci_poll_decision(None, &pushed, pushed_at.elapsed(), has_workflows)
                    }
                };
                let (decision, failures) = if decision == CiDecision::Red {
                    let (cwd, failed, link) = (cwd.clone(), checks.clone(), link.clone());
                    let logs = cx.background_spawn(async move {
                        ci_poll_failures(&link, linked(&link, hardened), &cwd, &failed)
                    });
                    let timer = cx.background_executor().timer(CI_LOGS_TIMEOUT);
                    let text = match futures::future::select(logs, timer).await {
                        Either::Left((text, _)) => text,
                        Either::Right(_) => Ok(ci_failures_text(&checks, |_| Err(ci_logs_timed_out()))),
                    };
                    match text {
                        Ok(text) => {
                            let written = text.clone();
                            cx.background_spawn(async move {
                                let written = ::factory::write_stage_file(
                                    &dir.join("ci-failures.md"),
                                    written.as_bytes(),
                                );
                                if let Err(e) = written {
                                    log::warn!("could not write {}: {e}", dir.display());
                                }
                            })
                            .await;
                            (decision, Some(text))
                        }
                        // The link refused the logs: the run stops for it,
                        // and nothing is written.
                        Err(note) => (CiDecision::Stop(note), None),
                    }
                } else {
                    (decision, None)
                };
                let stacked = pr_stacked(item, base.as_deref(), default.as_deref());
                let polled = (decision, checks, failures, stacked);
                let waiting = view
                    .update_in(cx, |ws, window, cx| {
                        ws.factory_ci_polled(&run_id, attempt, polled, window, cx)
                    })
                    .unwrap_or(false);
                if !waiting {
                    break;
                }
                cx.background_executor().timer(CI_POLL).await;
            }
        })
        .detach();
    }

    /// Whether `run_id` still has the `attempts` it had when an app job
    /// started: a Stop and Retry meanwhile began a new attempt, which the
    /// job's late result must not end.
    fn factory_on_attempts(&self, run_id: &str, attempts: usize) -> bool {
        self.factory
            .runs
            .get(run_id)
            .is_some_and(|l| l.run.attempts.len() == attempts)
    }

    /// Whether `run_id` is still running the `watch_ci` attempt a watcher
    /// started on (`attempt`: the attempt count then), here.
    fn factory_ci_live(&self, run_id: &str, attempt: usize) -> bool {
        self.factory.runs.get(run_id).is_some_and(|l| {
            l.held()
                && l.watching == Some(attempt)
                && l.run.attempts.len() == attempt
                && watching_ci(&l.run, &l.blueprint)
        })
    }

    /// The watch's push came back: note the commit and keep watching, or
    /// fail the run with git's error. `false`: stop watching.
    fn factory_ci_pushed(
        &mut self,
        run_id: &str,
        attempt: usize,
        pushed: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_ci_live(run_id, attempt) {
            return false;
        }
        match pushed {
            Ok(commit) => {
                if let Some(live) = self.factory.runs.get_mut(run_id) {
                    live.ci_watch = Some(CiWatch {
                        pushed: commit,
                        pushed_at: Instant::now(),
                    });
                }
                true
            }
            Err(reason) => {
                self.fail_factory_run(run_id, &reason, window, cx);
                false
            }
        }
    }

    /// What the next poll of a live watch needs: the pushed commit, when it
    /// was pushed, and the stage folder `ci-failures.md` goes in.
    fn factory_ci_target(&self, run_id: &str, attempt: usize) -> Option<(String, Instant, PathBuf)> {
        if !self.factory_ci_live(run_id, attempt) {
            return None;
        }
        let live = self.factory.runs.get(run_id)?;
        let watch = live.ci_watch.as_ref()?;
        let cur = live.run.current()?;
        let dir = ::factory::stage_dir(&live.cwd, &live.run.id, &cur.stage, cur.attempt);
        Some((watch.pushed.clone(), watch.pushed_at, dir))
    }

    /// Act on one poll of a live watch: keep waiting (`true`), or end the
    /// stage green or red with its outputs, or fail the run.
    fn factory_ci_polled(
        &mut self,
        run_id: &str,
        attempt: usize,
        (decision, checks, failures, stacked): (CiDecision, Vec<forge::CheckDetail>, Option<String>, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_ci_live(run_id, attempt) {
            return false;
        }
        // A stacked PR ([`pr_stacked`]: based on the branch below, as gh
        // reads it), which CI may skip.
        let (outcome, no_ci) = match stacked_decision(decision, stacked) {
            CiDecision::Wait => return true,
            CiDecision::Green { no_ci } => ("green", no_ci),
            CiDecision::NoCiStacked => {
                let Some(watch) = self
                    .factory
                    .runs
                    .get_mut(run_id)
                    .and_then(|l| l.ci_watch.take())
                else {
                    return false;
                };
                let outputs = no_ci_stacked_outputs(&watch.pushed);
                self.finish_factory_job(run_id, Some("green"), Ok(outputs), window, cx);
                return false;
            }
            CiDecision::Red => ("red", false),
            CiDecision::Merged => {
                let commit = self
                    .factory
                    .runs
                    .get(run_id)
                    .and_then(|l| l.ci_watch.as_ref())
                    .map(|w| w.pushed.clone());
                self.factory_ci_merged(run_id, attempt, commit, checks, window, cx);
                return false;
            }
            CiDecision::Stop(reason) => {
                if let Some(live) = self.factory.runs.get_mut(run_id) {
                    live.ci_watch = None;
                }
                self.fail_factory_run(run_id, &reason, window, cx);
                return false;
            }
        };
        let Some(watch) = self
            .factory
            .runs
            .get_mut(run_id)
            .and_then(|l| l.ci_watch.take())
        else {
            return false;
        };
        let outputs = ci_outputs(outcome, &watch.pushed, &checks, failures.as_deref(), no_ci);
        self.finish_factory_job(run_id, Some(outcome), Ok(outputs), window, cx);
        false
    }

    /// A live watch found its PR merged (by hand), at a poll or before its
    /// push (`commit`: what it pushed, `None` then): the run ends here,
    /// completed ([`::factory::Run::foreman_end`]), with the PR recorded as
    /// merged and `checks` as last read. Nothing is pushed or marked ready,
    /// and an item's next item starts.
    fn factory_ci_merged(
        &mut self,
        run_id: &str,
        attempt: usize,
        commit: Option<String>,
        checks: Vec<forge::CheckDetail>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_ci_live(run_id, attempt) {
            return;
        }
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.ci_watch = None;
        let url = open_pr_url(&live.run, &live.blueprint).unwrap_or_default();
        let outputs = merged_outputs(&url, commit.as_deref(), &checks);
        let step = live.run.foreman_end(outputs, &now);
        self.save_factory_run(run_id, cx);
        self.set_note(format!("‘{task}’: {PR_MERGED_NOTE}, so the run ends here: {url}"));
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Whether tab `tab_id` under `root` is a stage tab of a factory run
    /// that is active or ended moments ago: its end of turn is the run's
    /// business, not a "your turn" alert.
    pub(crate) fn factory_active_owns_tab(&self, root: &Path, tab_id: Option<u64>) -> bool {
        owns_tab(self.factory.runs.values(), root, tab_id)
    }

    /// Whether an active factory run of task `task_id` works in `path`: its
    /// member's PR is the run's business, not the PR watcher's.
    pub(crate) fn factory_run_owns_member(&self, task_id: &str, path: &Path) -> bool {
        self.factory
            .runs
            .values()
            .any(|l| l.run.is_active() && l.run.task_id == task_id && l.cwd == path)
    }

    /// Whether tab `tab_id` under `root` ran a factory attempt that is
    /// finished: it no longer holds the task's waiting pill.
    pub(crate) fn factory_finished_tab(&self, root: &Path, tab_id: Option<u64>) -> bool {
        finished_tab(self.factory.runs.values(), root, tab_id)
    }

    /// Title every tab `run_id`'s attempts opened for its stage, ticked once
    /// the attempt is finished, and recount its worktree's agent status
    /// without the finished ones. A tab already closed is skipped; one in a
    /// pane set that is not live is retitled in its saved record.
    fn retitle_factory_tabs(&mut self, run_id: &str, cx: &App) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let Some(task) = self.task_store.get(&live.run.task_id) else {
            return;
        };
        let titles = stage_tab_titles(&live.run, &live.blueprint, &task.agent_kind);
        let root = live.cwd.clone();
        let mut changed = false;
        for (tab_id, title) in titles {
            if let Some(tab) = self
                .panes
                .values_mut()
                .flat_map(|p| p.tabs.iter_mut())
                .find(|t| t.id == tab_id)
            {
                if tab.title != title {
                    tab.title = title;
                    changed = true;
                }
                continue;
            }
            let live_keys: Vec<&String> = self.panes.keys().collect();
            if let Some(record) = self
                .panes_state
                .worktrees
                .iter_mut()
                .filter(|(key, _)| !live_keys.contains(key))
                .flat_map(|(_, w)| w.tabs.iter_mut())
                .find(|t| t.id == tab_id)
                && record.title != title
            {
                record.title = title;
                changed = true;
            }
        }
        if changed {
            self.save_panes(cx);
        }
        self.refresh_agent_status(&root);
    }

    /// Whether tab `tab_id` is still open in pane `key`: in the live pane
    /// set, or, for a set that is not built (after a restart, or evicted
    /// while its sessions run on), in the saved tab records.
    pub(crate) fn factory_tab_open(&self, key: &str, tab_id: u64) -> bool {
        match self.panes.get(key) {
            Some(pane) => pane.tabs.iter().any(|t| t.id == tab_id),
            None => self
                .panes_state
                .worktrees
                .get(key)
                .is_some_and(|w| w.tabs.iter().any(|t| t.id == tab_id)),
        }
    }

    /// Once a second: read each running stage's result, or watch its agent
    /// for a stall; and read a stalled stage's late result.
    pub(crate) fn factory_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.linear_flush(cx);
        self.factory_sync_awake();
        if self.factory.runs.is_empty() {
            return;
        }
        // Runs another instance drives: read again, or taken over once
        // their holder lets go.
        self.factory_refresh_unheld(cx);
        // A CI watch with no watcher (the run was reloaded while watching):
        // start one. It pushes again, a no-op when the remote is current,
        // and its push time is now, so the no-checks and timeout clocks
        // start over after a restart (accepted: the run waits a little
        // longer, never less).
        let unwatched: Vec<(String, String)> = self
            .factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken)
            .filter(|l| needs_ci_watcher(&l.run, &l.blueprint, l.watching, l.preparing))
            .map(|l| (l.run.id.clone(), run_stage(&l.run)))
            .collect();
        // Through the launch, so an item's branch is checked first.
        for (id, stage) in unwatched {
            self.launch_factory_step(&id, Step::Foreman { stage }, window, cx);
        }
        let ids: Vec<String> = self
            .factory
            .runs
            .values()
            .filter(|l| ticks(l))
            .map(|l| l.run.id.clone())
            .collect();
        for id in ids {
            self.factory_tick_run(&id, window, cx);
        }
        // Every change that frees a slot drains the queue itself; this
        // starts what the runs loaded at startup left queued.
        self.factory_drain_queue(window, cx);
    }

    /// Hold keep-awake while factory runs are pending and Settings →
    /// Factory has it on, and let go when none is. The holder is shared
    /// with phone sharing, so either keeps the Mac awake.
    pub(crate) fn factory_sync_awake(&mut self) {
        let want = self.prefs.factory_keep_awake
            && awake_wanted(self.factory.runs.values(), self.task_store.tasks());
        if want != self.factory.awake {
            // What the holder confirmed, so a failed start is tried again.
            self.factory.awake = self.remote.set_factory_awake(want) && want;
        }
    }

    /// The time the morning summary counts from: when the Factory view was
    /// last closed, else when the app started.
    pub(crate) fn factory_summary_since(&self) -> u64 {
        self.prefs.factory_last_seen.unwrap_or(self.factory.started_at)
    }

    fn factory_tick_run(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.factory_stage_agent(run_id);
        // A send that failed last tick is tried once more, once its agent
        // may be typed to.
        let state = self.factory.runs.get(run_id).filter(|l| l.resend.is_some()).and_then(|l| {
            let tab_id = l.run.current()?.tab_id?;
            self.agent_tab_state(&l.cwd, tab_id, kind.as_ref()?)
        });
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            let running = matches!(live.run.state, RunState::Running { .. });
            let attempts = live.run.attempts.len();
            let readable = live.watch.still_for().is_some();
            if let Some((text, nudge)) = resend_due(&mut live.resend, running, attempts, state, readable) {
                self.type_into_stage(run_id, text, nudge, window, cx);
            }
        }
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        if matches!(live.run.state, RunState::Limited { .. }) {
            return self.factory_tick_limited(run_id, window, cx);
        }
        let stalled = live.run.is_stalled();
        if !stalled && !matches!(live.run.state, RunState::Running { .. }) {
            return;
        }
        let Some(cur) = live.run.current() else {
            return;
        };
        let Some(tab_id) = cur.tab_id else {
            return;
        };
        let nudges = cur.nudges;
        let Some((prompt_path, result_path)) = attempt_paths(live) else {
            return;
        };
        let cwd = live.cwd.clone();
        let tab_open = self.factory_tab_open(&live.member_key, tab_id);
        let state = kind
            .as_ref()
            .and_then(|kind| self.agent_tab_state(&cwd, tab_id, kind));
        // This tab's own record only: `agent_tab_state` may fall back to a
        // legacy untagged record left by an earlier agent in the worktree.
        let reported = self
            .conductor
            .state(&crate::conductor::AgentTarget::new(&cwd, Some(tab_id)))
            .is_some();
        // The same record as `state`: its last change is its hook activity.
        let signal_at = kind.as_ref().and_then(|kind| {
            let target = self.agent_selection_target(
                crate::conductor::AgentTarget::new(&cwd, Some(tab_id)),
                kind,
            );
            self.conductor.signaled_at(&target)
        });
        let member_key = live.member_key.clone();
        // Read while stalled too: the lines on screen at a resume are the
        // stale ones then.
        let every = if stalled {
            CAPTURE_EVERY_PARKED
        } else {
            CAPTURE_EVERY
        };
        let screen = self.factory_tab_screen(run_id, &member_key, tab_id, every, window, cx);
        let counts = match (&kind, &screen) {
            (Some(kind), Some((text, _))) => screen_counts(kind, text),
            _ => Vec::new(),
        };
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        // A Restack is rebasing the worktree: a stalled run is neither
        // resumed nor read until it is done (Restack refuses while its tab
        // is open, so its agent is not expected back meanwhile).
        if stalled && self.factory.restacking.contains(&live.run.task_id) {
            return;
        }
        let at = Instant::now();
        let read = screen.as_ref().map(|(text, read_at)| ScreenRead {
            text,
            at: *read_at,
            counts,
        });
        live.watch.observe(tab_id, state, signal_at, read, at);
        let bp = &live.blueprint;
        let polled = live.probe.poll(&result_path);
        if stalled {
            // Parked with no result: only a late result moves it on, once
            // the user has unblocked the agent (a folder-trust prompt, a
            // "continue" typed into its tab).
            let Some(polled) = polled else {
                // Its agent is working again (the user answered a
                // folder-trust prompt, typed "continue"): the run is
                // running again, and the usual watch takes it from here.
                // One parked by its screen is back only on hook activity
                // since: Codex says "running" at its approval prompt.
                if stalled_agent_back(tab_open, state)
                    && live
                        .watch
                        .back_from_park(live.run.parked_on.is_some(), signal_at)
                    && live.run.resume_stalled()
                {
                    live.launched_at = None;
                    live.idle_since = None;
                    live.watch.resumed();
                    live.seen_record |= reported;
                    self.save_factory_run(run_id, cx);
                    cx.notify();
                }
                return;
            };
            live.run.resume_stalled();
            live.launched_at = None;
            live.idle_since = None;
            live.watch.resumed();
            let index = live.run.attempts.len().saturating_sub(1);
            let step = match polled {
                Ok(result) => live.run.apply_result(bp, result, &now),
                Err(e) => live.run.apply_unreadable(&e, &now),
            };
            return self.factory_route_result(run_id, index, step, window, cx);
        }
        let reported_before = live.seen_record;
        let quiet_before = live.idle_since.is_some();
        if reported {
            live.launched_at = None;
            live.seen_record = true;
        }
        if state == Some(AgentState::Idle) {
            live.idle_since.get_or_insert_with(Instant::now);
        } else {
            live.idle_since = None;
        }
        // The record's activity line and the header's Pause follow these.
        if live.seen_record != reported_before || live.idle_since.is_some() != quiet_before {
            cx.notify();
        }
        let quiet_for = live.watch.quiet_for(at);
        // A working agent's screen is not even matched: see `screen_stop`.
        let working = matches!(state, Some(AgentState::Running | AgentState::Unknown))
            && quiet_for.is_none_or(|q| q < QUIET_AFTER);
        let text = screen.as_ref().map(|(text, _)| text.as_str());
        let cause = match (&kind, text) {
            (Some(kind), Some(text)) if !working => {
                screen_cause_since(kind, text, chrono::Utc::now(), live.watch.baseline())
            }
            _ => None,
        };
        let view = TickView {
            probed: polled.is_some(),
            tab_open,
            result_pending: has_content(&result_path),
            reported,
            reported_before,
            launched_for: live.launched_at.map(|at| at.elapsed()),
            reloaded: live.reloaded,
            idle_for: live.idle_since.map(|at| at.elapsed()),
            nudges,
            paused: live.run.paused,
            signal: state,
            quiet_for,
            waiting_for: live.watch.waiting_for(at),
            still_for: live.watch.still_for(),
            screen: cause.as_ref().map(StopCause::kind),
        };
        let mut decision = tick_decision(&view);
        // An answer is being typed: whether its agent is there is being
        // checked, and the check decides what happens if it is not.
        if live.typing_answer.is_some()
            && matches!(
                decision,
                TickDecision::Park(_) | TickDecision::Nudge | TickDecision::Stopped(_)
            )
        {
            decision = TickDecision::Wait;
        }
        let index = live.run.attempts.len().saturating_sub(1);
        let step = match (decision, polled) {
            (TickDecision::Apply, Some(Ok(result))) => {
                Some(live.run.apply_result(bp, result, &now))
            }
            (TickDecision::Apply, Some(Err(e))) => Some(live.run.apply_unreadable(&e, &now)),
            (TickDecision::Park(cause), _) => Some(live.run.stalled(cause, &now)),
            (TickDecision::Nudge, _) => {
                if let Some(cur) = live.run.current_mut() {
                    cur.nudges += 1;
                }
                // The next wait starts after the nudge.
                live.idle_since = None;
                self.save_factory_run(run_id, cx);
                let text = nudge_line(&result_path, &prompt_path);
                self.type_into_stage(run_id, text, true, window, cx);
                None
            }
            (TickDecision::Stopped(stop), _) => {
                let cause = cause
                    .filter(|c| c.kind() == stop)
                    .unwrap_or(StopCause::Unknown);
                return self.factory_screen_stop(run_id, cause, text, window, cx);
            }
            (TickDecision::Apply | TickDecision::Wait, _) => None,
        };
        if let Some(step) = step {
            self.factory_route_result(run_id, index, step, window, cx);
        }
    }
}

/// Whether `run` keeps Restack from rebasing its worktree while its tab is
/// open (`tab_open`): it is stalled, or waits out a usage limit, and its
/// agent may start working again at any moment (the owner answers in the
/// tab, or the limit resets).
pub(crate) fn restack_waits_on(run: &Run, tab_open: bool) -> bool {
    tab_open && (run.is_stalled() || matches!(run.state, RunState::Limited { .. }))
}

/// Whether any of `runs` is pending: running, queued or waiting out a
/// usage limit, so the Mac should stay awake for it. A run waiting on the
/// owner, or finished, is not.
pub(crate) fn factory_wants_awake<'a>(runs: impl IntoIterator<Item = &'a Run>) -> bool {
    runs.into_iter().any(|r| {
        matches!(
            r.state,
            RunState::Running { .. } | RunState::Queued { .. } | RunState::Limited { .. }
        )
    })
}

/// Whether the Mac should stay awake for `runs`: one of the
/// [`driven_runs`] among them is pending ([`factory_wants_awake`]).
fn awake_wanted<'a>(runs: impl IntoIterator<Item = &'a LiveRun>, tasks: &[worktrees::Task]) -> bool {
    factory_wants_awake(driven_runs(runs, tasks))
}

/// Whether the tick takes `live`: a run this instance drives that is
/// running, stalled, or waiting out a usage limit.
fn ticks(live: &LiveRun) -> bool {
    live.held()
        && (matches!(
            live.run.state,
            RunState::Running { .. } | RunState::Limited { .. }
        ) || live.run.is_stalled())
}

/// How often the screen of a running stage's tab whose pane set is not
/// built is read again from its tmux session.
const CAPTURE_EVERY: Duration = Duration::from_secs(2);

/// [`CAPTURE_EVERY`] for a run that stays parked: its screen only matters
/// for the lines that are stale when it resumes.
const CAPTURE_EVERY_PARKED: Duration = Duration::from_secs(30);

/// Reading a stage tab's screen, and parking its run on what it shows.
impl HarnessWorkspace {
    /// The text on run `run_id`'s tab `tab_id` in pane set `key`, and when
    /// it was read: from the app's own terminal when it can show it; else
    /// the last read of its tmux session, at most `every` × 2 old (another
    /// is started every `every`, off the UI thread, and lands for a later
    /// tick). `None` when it cannot be read, and while the user has the tab
    /// scrolled back.
    fn factory_tab_screen(
        &mut self,
        run_id: &str,
        key: &str,
        tab_id: u64,
        every: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(String, Instant)> {
        if let Some(pane) = self.panes.get(key) {
            let tab = pane.tabs.iter().find(|t| t.id == tab_id)?;
            let TabContent::Terminal(term) = &tab.content else {
                return None;
            };
            match term.read(cx).visible_text(cx) {
                crate::terminal_pane::ScreenText::Shown(text) => {
                    return Some((text, Instant::now()));
                }
                crate::terminal_pane::ScreenText::ScrolledBack => return None,
                // No terminal yet: its tmux session may still show it.
                crate::terminal_pane::ScreenText::NotReady => {}
            }
        }
        if !self.has_tmux {
            return None;
        }
        let live = self.factory.runs.get_mut(run_id)?;
        let last = live
            .watch
            .captured
            .as_ref()
            .filter(|(t, _, at)| *t == tab_id && at.elapsed() <= every * 2);
        let screen = last.and_then(|(_, text, at)| Some((text.clone()?, *at)));
        let due = last.is_none_or(|(_, _, at)| at.elapsed() >= every);
        if last.is_none() {
            live.watch.captured = None;
        }
        if due && !live.watch.capturing {
            let asked = live.watch.capture_started();
            let attempts = live.run.attempts.len();
            // `=name:`, the exact session (a bare name also matches a
            // longer one it prefixes); `=name` alone is no pane target.
            let target = format!("={}:", crate::tmux::session_name(key, tab_id));
            let run_id = run_id.to_string();
            cx.spawn_in(window, async move |view, cx| {
                let text = cx
                    .background_spawn(async move {
                        crate::tmux::run_bounded(
                            &["capture-pane", "-p", "-J", "-t", &target],
                            Duration::from_secs(2),
                        )
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    })
                    .await;
                let _ = view.update(cx, |ws, _| {
                    let current = ws.factory_on_attempt(&run_id, attempts, tab_id);
                    if let Some(live) = ws.factory.runs.get_mut(&run_id) {
                        live.watch.capture_landed(tab_id, text, asked, current);
                    }
                });
            })
            .detach();
        }
        screen
    }

    /// Run `run_id`'s agent stopped for `cause`, read from `screen`: a limit
    /// that resets far off, or shows no reset, moves the stage to another
    /// agent ([`Run::limit_switch`]); else it is waited out
    /// ([`Run::limited`]); anything else parks the run with its note, which
    /// the notification says too.
    fn factory_screen_stop(
        &mut self,
        run_id: &str,
        cause: StopCause,
        screen: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.factory_stage_agent(run_id) else {
            return;
        };
        if let StopCause::Limit { until } = &cause {
            let until = until.map(|u| u.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            if let Some(to) = self.factory_limit_switch_to(run_id, &agent, until.as_deref()) {
                return self.factory_limit_switch(run_id, &agent, &to, window, cx);
            }
        }
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let stage = run_stage(&live.run);
        let parked = match &cause {
            StopCause::Login => "login",
            StopCause::Permission { .. } => "permission",
            StopCause::Trust => "trust",
            StopCause::Limit { .. } | StopCause::Unknown => "unknown",
        };
        let note = match cause {
            StopCause::Limit { until } => {
                let until = until.unwrap_or_else(|| {
                    chrono::Utc::now()
                        + chrono::TimeDelta::from_std(LIMIT_NO_RESET_WAIT).unwrap_or_default()
                });
                let until = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                live.idle_since = None;
                live.limit = LimitWait::default();
                // What is on screen now is stale for the continue, and the
                // record's stamp tells an agent the owner continued.
                live.watch.parked();
                match limit_or_park(&mut live.run, &agent, &until, &now_rfc3339()) {
                    // The third limit in a row parks, as below.
                    Some(note) => note,
                    None => {
                        self.save_factory_run(run_id, cx);
                        return self.apply_factory_step(run_id, Step::Park, window, cx);
                    }
                }
            }
            StopCause::Login => login_note(&agent_display(&agent)),
            StopCause::Permission { line } => permission_note(&stage, &line),
            StopCause::Trust => {
                let line = screen.and_then(|s| prompt_line(&agent, s, live.watch.baseline()));
                permission_note(&stage, line.as_deref().unwrap_or("a folder-trust prompt"))
            }
            StopCause::Unknown => unknown_note(&stage),
        };
        self.factory_park_on_screen(run_id, &note, parked, &agent, window, cx);
    }

    /// Park running run `run_id` with `note`, read from its `agent`'s
    /// screen (`cause`: what [`::factory::ParkedOn`] keeps), and say so.
    fn factory_park_on_screen(
        &mut self,
        run_id: &str,
        note: &str,
        cause: &str,
        agent: &AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let parked_on = ::factory::ParkedOn {
            cause: cause.to_string(),
            agent: agent.as_str().to_string(),
        };
        live.run.stalled_on(note, parked_on, &now);
        if !live.run.is_stalled() {
            return;
        }
        live.idle_since = None;
        live.watch.parked();
        self.factory_parked_with(run_id, Some(note), cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }
}

/// Waiting out a usage limit: the tick of a limited run, and its continue.
impl HarnessWorkspace {
    /// A tick of run `run_id`, which waits out its agent's usage limit: a
    /// result its agent wrote meanwhile is applied, and an agent the owner
    /// continued in its tab is taken as continued; once the limit is due
    /// ([`limit_due`]), or the user asked to continue now, its screen is
    /// read and the run continues as [`limit_decision`] says.
    fn factory_tick_limited(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.factory_stage_agent(run_id);
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let RunState::Limited { until, .. } = &live.run.state else {
            return;
        };
        let until = until.clone();
        // A Restack is rebasing the worktree: nothing wakes its agent.
        if self.factory.restacking.contains(&live.run.task_id) {
            return;
        }
        let Some((_, result_path)) = attempt_paths(live) else {
            return;
        };
        let due = live.limit.now || limit_due(&until, chrono::Utc::now()).is_some();
        let cwd = live.cwd.clone();
        let member_key = live.member_key.clone();
        let tab_id = live.run.current().and_then(|a| a.tab_id);
        let tab_open = tab_id.is_some_and(|t| self.factory_tab_open(&member_key, t));
        let (state, signal_at, reported) = match (tab_id, &kind) {
            (Some(tab_id), Some(kind)) => {
                let target = crate::conductor::AgentTarget::new(&cwd, Some(tab_id));
                let reported = self.conductor.state(&target).is_some();
                let signal_at = self
                    .conductor
                    .signaled_at(&self.agent_selection_target(target, kind));
                (self.agent_tab_state(&cwd, tab_id, kind), signal_at, reported)
            }
            _ => (None, None, false),
        };
        // Its screen only matters once the limit is due.
        let screen = match tab_id {
            Some(tab_id) if due && tab_open => {
                self.factory_tab_screen(run_id, &member_key, tab_id, CAPTURE_EVERY, window, cx)
            }
            _ => None,
        };
        let slot_free = self.factory_limit_slot_free(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let at = Instant::now();
        let due_for = limit_due_for(&mut live.limit, &until, chrono::Utc::now(), at);
        if !slot_free {
            // Its wait for a readable screen starts once a slot is free.
            live.limit.due_since = None;
        }
        // A read from before a menu option was typed says nothing of it.
        let picked_at = live.limit.picked.map(|(_, p)| p);
        let read = match (&kind, &screen, tab_id) {
            (Some(kind), Some((text, read_at)), Some(tab_id))
                if picked_at.is_none_or(|p| *read_at > p) =>
            {
                let counts = screen_counts(kind, text);
                live.watch.observe(
                    tab_id,
                    state,
                    signal_at,
                    Some(ScreenRead {
                        text,
                        at: *read_at,
                        counts,
                    }),
                    at,
                );
                Some(reset_screen(kind, text, chrono::Utc::now(), live.watch.baseline()))
            }
            _ => None,
        };
        // Its record changed since the limit, and it runs (or reports a
        // state this build does not know, which only a change makes
        // news): the owner typed to it. The stamp is seeded on the first
        // tick after a restart.
        let changed = live.watch.back_from_park(true, signal_at);
        let back = limit_back(changed, tab_open, state);
        let polled = live.probe.poll(&result_path);
        let view = LimitView {
            probed: polled.is_some(),
            back,
            busy: live.limit.busy,
            due_for,
            tab_open,
            gone: live.seen_record && !reported,
            picked: live
                .limit
                .picked
                .map(|(n, p)| (n, at.saturating_duration_since(p))),
            screen: read,
            signal: state,
            still_for: live.watch.still_for(),
            moved: live.watch.moved(),
            slot_free,
        };
        match limit_decision(&view) {
            LimitDecision::Wait => {}
            LimitDecision::Apply => {
                let Some(polled) = polled else {
                    return;
                };
                limit_continued(live);
                let now = super::now_stamp();
                let index = live.run.attempts.len().saturating_sub(1);
                let step = match polled {
                    Ok(result) => live.run.apply_result(&live.blueprint, result, &now),
                    Err(e) => live.run.apply_unreadable(&e, &now),
                };
                self.factory_route_result(run_id, index, step, window, cx);
            }
            LimitDecision::Continue => self.factory_limit_go_on(run_id, window, cx),
            LimitDecision::Fresh => self.factory_limit_fresh(run_id, window, cx),
            LimitDecision::Send(send) => {
                live.limit.busy = true;
                self.factory_limit_send(run_id, send, window, cx);
            }
            LimitDecision::ParkLimit => {
                let Some(kind) = kind else {
                    return;
                };
                limit_continued(live);
                let note = limit_note(&agent_display(&kind));
                self.factory_park_on_screen(run_id, &note, "unknown", &kind, window, cx);
            }
            LimitDecision::Stopped(cause) => {
                limit_continued(live);
                let text = screen.as_ref().map(|(text, _)| text.as_str());
                self.factory_screen_stop(run_id, cause, text, window, cx);
            }
        }
    }

    /// The limited runs whose continue is on its way (keys sent, or a menu
    /// option typed): each takes its slot already.
    fn factory_limit_reserved(&self) -> usize {
        self.factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken)
            .filter(|l| matches!(l.run.state, RunState::Limited { .. }))
            .filter(|l| l.limit.busy || l.limit.picked.is_some())
            .count()
    }

    /// The limited runs whose limit is due (or **Continue now**), waiting
    /// to continue, each as `(until, id)`: none whose continue is on its
    /// way, or whose task a Restack is rebasing.
    fn factory_limits_due(&self) -> Vec<(&str, &str)> {
        let now = chrono::Utc::now();
        self.factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken && !l.limit.busy && l.limit.picked.is_none())
            .filter(|l| !self.factory.restacking.contains(&l.run.task_id))
            .filter_map(|l| match &l.run.state {
                RunState::Limited { until, .. } if l.limit.now || limit_due(until, now).is_some() => {
                    Some((until.as_str(), l.run.id.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether limited run `run_id` may continue now: its turn among the
    /// runs whose limit is due has a free slot ([`limit_continues`]).
    fn factory_limit_slot_free(&self, run_id: &str) -> bool {
        let runs = self.factory_queue_runs();
        let due = self.factory_limits_due();
        limit_continues(&runs, self.prefs.factory_max_active, self.factory_limit_reserved(), &due)
            .iter()
            .any(|id| id == run_id)
    }

    /// Send `send` to limited run `run_id`'s agent, once it is seen alive
    /// there, as `type_into_stage` does; [`Self::factory_limit_sent`] takes
    /// it from there. Without tmux nothing confirms a send: one to an agent
    /// seen alive is taken as sent (a menu option then gets its Enter).
    fn factory_limit_send(
        &mut self,
        run_id: &str,
        send: LimitSend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) else {
            return;
        };
        let attempt = live.run.attempts.len();
        let key = live.member_key.clone();
        let cwd = live.cwd.clone();
        let session = crate::tmux::session_name(&key, tab_id);
        if !self.has_tmux {
            let alive = self.direct_agent_alive(&cwd, tab_id, cx);
            if alive {
                match &send {
                    LimitSend::Line(text) => crate::tmux::send_keys_async(&session, text),
                    LimitSend::Pick(n) => crate::tmux::send_keys_async(&session, &n.to_string()),
                    LimitSend::Enter | LimitSend::Check => {}
                }
            }
            return self.factory_limit_sent(run_id, attempt, tab_id, &send, Some(alive), window, cx);
        }
        let run_id = run_id.to_string();
        let target = crate::conductor::AgentTarget::new(&cwd, Some(tab_id));
        cx.spawn_in(window, async move |view, cx| {
            let job = send.clone();
            let outcome = cx
                .background_spawn(async move {
                    let alive = super::state::tmux_agent_alive(&target, &key);
                    let sent = alive == Some(true)
                        && match &job {
                            LimitSend::Line(text) => crate::tmux::send_keys(&session, text),
                            LimitSend::Pick(n) => crate::tmux::send_key(&session, &n.to_string()),
                            LimitSend::Enter => crate::tmux::send_key(&session, "Enter"),
                            LimitSend::Check => true,
                        };
                    delivered(alive, sent)
                })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.factory_limit_sent(&run_id, attempt, tab_id, &send, outcome, window, cx);
            });
        })
        .detach();
    }

    /// Sending `send` to limited run `run_id`'s agent, on attempt `attempt`
    /// in tab `tab_id`, came to `outcome` ([`delivered`]): the run goes on
    /// as [`limit_outcome`] says.
    #[allow(clippy::too_many_arguments)]
    fn factory_limit_sent(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        send: &LimitSend,
        outcome: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_attempt = self.factory_on_attempt(run_id, attempt, tab_id);
        let kind = self.factory_stage_agent(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if !on_attempt || !matches!(live.run.state, RunState::Limited { .. }) {
            live.limit.busy = false;
            return;
        }
        match limit_outcome(&mut live.limit, send, outcome, Instant::now()) {
            LimitOutcome::Picked(_) | LimitOutcome::Retry => cx.notify(),
            LimitOutcome::Continue => self.factory_limit_go_on(run_id, window, cx),
            LimitOutcome::Fresh => self.factory_limit_fresh(run_id, window, cx),
            LimitOutcome::ParkUnread => {
                limit_continued(live);
                self.factory_screen_stop(run_id, StopCause::Unknown, None, window, cx);
            }
            LimitOutcome::ParkUntyped => {
                let Some(kind) = kind else {
                    return;
                };
                let stage = run_stage(&live.run);
                limit_continued(live);
                let note = type_failed_note(&stage, "its agent could not be reached");
                self.factory_park_on_screen(run_id, &note, "unknown", &kind, window, cx);
            }
        }
    }

    /// Limited run `run_id` is running its stage again, with nothing more
    /// typed ([`limit_continued`]); its agent's hold may end.
    fn factory_limit_go_on(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if !limit_continued(live) {
            return;
        }
        self.save_factory_run(run_id, cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// The agent running run `run_id`'s stage moves to now that its `agent`
    /// hit a usage limit that resets at `until` (RFC 3339; `None` when none
    /// was shown): one of [`limit_switch_agents`] as [`Run::limit_switch`]
    /// picks it, or `None` to wait the limit out.
    fn factory_limit_switch_to(&self, run_id: &str, agent: &AgentKind, until: Option<&str>) -> Option<AgentKind> {
        let live = self.factory.runs.get(run_id)?;
        let held = held_agents(&holding_runs(self.factory.runs.values(), self.task_store.tasks()));
        // An agent turned off in Settings is not taken.
        let disabled = |kind: &AgentKind| self.prefs.agents.get(kind.as_str()).is_some_and(|p| p.disabled);
        let others = limit_switch_agents(
            &live.blueprint,
            &|kind| !disabled(kind) && agent_on_path(kind),
            &|kind| self.has_command_override(kind),
            &held,
        );
        let others: Vec<&str> = others.iter().map(String::as_str).collect();
        live.run
            .limit_switch(agent.as_str(), until, &now_rfc3339(), &others)
            .map(|kind| AgentKind::from(kind.as_str()))
    }

    /// Run `run_id`'s stage agent `from` hit a far-off usage limit: the
    /// stage starts over in a fresh attempt on `to` ([`Run::switch_agent`]),
    /// its old tab closes, and a note says so.
    fn factory_limit_switch(
        &mut self,
        run_id: &str,
        from: &AgentKind,
        to: &AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.limit = LimitWait::default();
        live.idle_since = None;
        let stage = run_stage(&live.run);
        let before = live.run.attempts.len();
        let step = live.run.switch_agent(&live.blueprint, from.as_str(), to.as_str(), &now);
        self.save_factory_run(run_id, cx);
        if let Some((task, _)) = self.factory_task(run_id) {
            self.set_note(limit_switch_note(&task, &stage, from, to));
        }
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Limited run `run_id`'s agent is gone (its tab closed, or its process
    /// exited): the stage starts over in a fresh attempt ([`limit_fresh`]).
    fn factory_limit_fresh(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let (before, step) = limit_fresh(live, &now);
        self.save_factory_run(run_id, cx);
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// **Continue now** on limited run `run_id`: its limit is taken as due
    /// from now, and it continues as it would at the reset.
    pub(crate) fn factory_continue_now(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(live) = self
            .factory
            .runs
            .get_mut(run_id)
            .filter(|l| l.held() && matches!(l.run.state, RunState::Limited { .. }))
        else {
            return;
        };
        live.limit.now = true;
        self.factory_tick_limited(run_id, window, cx);
        cx.notify();
    }
}

/// The user's controls on a running stage: Stop, Pause, Resume and Nudge,
/// called from the Factory view's run header.
impl HarnessWorkspace {
    /// Stop run `run_id`: close its current attempt's tab, so its agent
    /// stops working the worktree, and fail the run with
    /// [`::factory::STOPPED_REASON`]. Retry starts the stage again.
    pub(crate) fn factory_stop(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        // Stop on any run of a split idea's chain stops the whole chain.
        if let Some(idea) = self.factory_chain_of(run_id)
            && self
                .factory
                .runs
                .get(&idea)
                .is_some_and(|l| matches!(l.run.state, RunState::Split { .. }))
        {
            return self.factory_stop_idea(&idea, window, cx);
        }
        let Some(live) = self
            .factory
            .runs
            .get(run_id)
            .filter(|l| l.held() && l.run.is_active())
        else {
            return;
        };
        // The handoff stage, or a stage whose tab is not open yet, has none.
        if let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) {
            let key = live.member_key.clone();
            self.close_tab_in(&key, tab_id, window, cx);
        }
        let now = super::now_stamp();
        let tasks_root = self.data_dir.join("tasks");
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.typing_answer = None;
        live.idle_since = None;
        // An idea stopped on its plan's approval loses the items a split
        // left on disk, which the stopped idea would otherwise keep.
        let runs_dir = ::factory::runs_dir(&tasks_root, &live.task_slug);
        let step = stop_run(&mut live.run, &live.blueprint, &runs_dir, &now);
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// **Mark as done** on run `run_id`, stuck: close its current attempt's
    /// tab, so its agent stops working the worktree, and complete the run
    /// by hand ([`mark_done_run`]), not as a failure. Nothing is pushed, no
    /// PR is opened or changed and no work of the run's is touched; only a
    /// rebase it left in progress is aborted, as on Stop. An item
    /// counts as completed: its chain goes on as after a normal completion
    /// ([`Self::factory_chain_finished`]), so it is marked only in its turn
    /// and, unless it is the last, once started ([`chain_allows_mark_done`]),
    /// else a note says why. Only the run itself is marked, never its whole
    /// chain; a split idea (its items carry the work) is not marked.
    pub(crate) fn factory_mark_done(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        // An idea split into items (stopped or not) is moved on by them.
        if self.factory_chain_of(run_id).as_deref() == Some(run_id) {
            return;
        }
        // An item only in its turn, and once the next item has a branch
        // to be cut from.
        if let Some((idea, _)) = self.factory_item_of(run_id) {
            let items = self.factory_chain_items(&idea);
            let allowed = self
                .factory
                .runs
                .get(run_id)
                .is_some_and(|l| chain_allows_mark_done(&l.run, &items));
            if !allowed {
                let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
                self.set_error_note(format!("‘{task}’: {ITEM_MARK_DONE_NOTE}"));
                cx.notify();
                return;
            }
        }
        let Some(live) = self.factory.runs.get(run_id).filter(|l| {
            l.held() && !matches!(l.run.state, RunState::Completed | RunState::Split { .. })
        }) else {
            return;
        };
        if let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) {
            let key = live.member_key.clone();
            self.close_tab_in(&key, tab_id, window, cx);
        }
        let now = super::now_stamp();
        let tasks_root = self.data_dir.join("tasks");
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.typing_answer = None;
        live.idle_since = None;
        let runs_dir = ::factory::runs_dir(&tasks_root, &live.task_slug);
        if mark_done_run(&mut live.run, &live.blueprint, &runs_dir, &now) != Step::Finish {
            return;
        }
        // As a completion's `Step::Finish` does, without its "finished"
        // notification: the owner just did this.
        self.save_factory_run(run_id, cx);
        // Marked at a conflict or catch-up stage: the rebase it may have
        // left is aborted, as on Stop, before the chain's next item can
        // put the worktree on its branch (it waits on the abort,
        // [`queued_waits_on_jobs`]).
        self.factory_abort_left_rebase(run_id, cx);
        self.factory_chain_finished(run_id, cx);
        // The last item of a stopped chain: the idea is done with too.
        if let Some((idea, _)) = self.factory_item_of(run_id) {
            let items = self.factory_chain_items(&idea);
            if let Some(live) = self
                .factory
                .runs
                .get_mut(&idea)
                .filter(|l| l.held() && stopped_chain_done(&l.run, &items))
            {
                live.run.mark_done(&live.blueprint, &now);
                self.save_factory_run(&idea, cx);
            }
        }
        cx.notify();
        // Its slot, and its chain's next item, may start.
        self.factory_drain_queue(window, cx);
    }

    /// The row menu's **Mark as done** on run `run_id`: what its row offers
    /// now ([`Self::factory_row_mark_done`]) decides, so a run that left
    /// Failed since the menu opened (retried elsewhere) is left alone.
    pub(crate) fn factory_row_mark_done_click(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offer = self
            .factory_board
            .iter()
            .find(|e| e.run.id == run_id)
            .map_or(RowMarkDone::None, |e| self.factory_row_mark_done(e));
        // The board is read in the background: a run loaded here goes by
        // its own state too.
        let loaded_failed = self
            .factory
            .runs
            .get(run_id)
            .is_none_or(|l| matches!(l.run.state, RunState::Failed { .. }));
        match offer {
            RowMarkDone::Live if loaded_failed => self.factory_mark_done(run_id, window, cx),
            RowMarkDone::History if loaded_failed => self.factory_mark_done_history(run_id, cx),
            _ => cx.notify(),
        }
    }

    /// The row menu's **Mark as done** on failed run `run_id` that is
    /// history ([`RowMarkDone::History`]: its task is archived, or a later
    /// run replaced it): marked done and saved, and nothing else. No tab is
    /// closed, no rebase aborted, no chain moved on and no queued run
    /// started, as its worktree is gone or the later run's. A run this
    /// instance has loaded (and holds) is marked there; any other is marked
    /// on disk under its lease ([`mark_done_on_disk`]), never loaded. The
    /// board is read again, its archived task's entries with it.
    pub(crate) fn factory_mark_done_history(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(e) = self.factory_board.iter().find(|e| e.run.id == run_id) else {
            return;
        };
        if self.factory_row_mark_done(e) != RowMarkDone::History {
            return;
        }
        let slug = e.task_slug.clone();
        let task = e.task_name.clone();
        // A failed run never awaits a split's approval, the one thing the
        // workflow is read for: the current one of its name stands in for
        // a saved one that cannot be read.
        let bp = self
            .factory_entry_blueprint(e)
            .unwrap_or_else(|| workflow_named(&self.factory.workflows, &e.run.blueprint))
            .clone();
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &slug);
        let now = super::now_stamp();
        // Loaded here: never leased a second time (this instance holds it).
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if !live.held() || !matches!(live.run.state, RunState::Failed { .. }) {
                return;
            }
            live.typing_answer = None;
            live.idle_since = None;
            if mark_done_run(&mut live.run, &live.blueprint, &runs_dir, &now) == Step::Finish {
                self.save_factory_run(run_id, cx);
            }
            cx.notify();
            return;
        }
        match mark_done_on_disk(&runs_dir, run_id, &bp, &now) {
            Ok(DiskMarkDone::Marked | DiskMarkDone::Unchanged) => {}
            Ok(DiskMarkDone::Elsewhere) => {
                self.set_error_note(format!(
                    "‘{task}’: another openOrchestra instance is running this run."
                ));
                cx.notify();
                return;
            }
            Err(e) => log::warn!("could not mark factory run {run_id} done: {e}"),
        }
        self.factory_load.drop_archived(&mut self.factory_archived, &slug);
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// Stop split idea `idea` ([`Run::stop_idea`]): its current item's tab
    /// closes, that item and every queued or held one are marked "stopped
    /// by you" (kept on disk), and the idea is Failed. Retry on any run of
    /// the chain resumes it at the stopped item.
    fn factory_stop_idea(&mut self, idea: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(idea).filter(|l| l.held()) else {
            return;
        };
        let bp = live.blueprint.clone();
        let key = live.member_key.clone();
        let mut idea_run = live.run.clone();
        let mut items = self.factory_chain_items(idea);
        // The tabs of the items still at work, read before the stop.
        let tabs: Vec<u64> = items
            .iter()
            .filter(|r| r.is_active())
            .filter_map(|r| r.current().and_then(|a| a.tab_id))
            .collect();
        let active: Vec<String> = items.iter().filter(|r| r.is_active()).map(|r| r.id.clone()).collect();
        let now = super::now_stamp();
        if !idea_run.stop_idea(&mut items, &bp, &now) {
            return;
        }
        for tab_id in tabs {
            self.close_tab_in(&key, tab_id, window, cx);
        }
        for item in &items {
            if let Some(live) = self.factory.runs.get_mut(&item.id) {
                live.typing_answer = None;
                live.idle_since = None;
            }
        }
        // The items first: a stopped idea whose items were not saved yet
        // is repaired on load ([`repair_stopped_chain`]).
        self.factory_put_chain_items(items, cx);
        // An item stopped at its conflict stage leaves no rebase behind.
        for id in &active {
            self.factory_abort_left_rebase(id, cx);
        }
        if let Some(live) = self.factory.runs.get_mut(idea) {
            live.run = idea_run;
        }
        self.save_factory_run(idea, cx);
        cx.notify();
        // The stopped item's slot is free.
        self.factory_drain_queue(window, cx);
    }

    /// Pause run `run_id`'s running stage: mark it paused, so the tick
    /// neither nudges nor parks its idle agent, and press Escape in its tab
    /// to interrupt the agent. Should the agent not be there, or the key not
    /// go through, the pause is undone and the tick handles the stage as
    /// before. Needs tmux to press the key; without it nothing happens.
    pub(crate) fn factory_pause(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_tmux || !self.factory_actionable(run_id, cx) {
            return;
        }
        if !self.factory_pause_ready(run_id) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        // No tab to interrupt: a pause would never be undone.
        let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) else {
            return;
        };
        if !live.run.pause() {
            return;
        }
        let attempt = live.run.attempts.len();
        let key = live.member_key.clone();
        let target = crate::conductor::AgentTarget::new(&live.cwd, Some(tab_id));
        let session = crate::tmux::session_name(&key, tab_id);
        self.save_factory_run(run_id, cx);
        cx.notify();
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let pressed = cx
                .background_spawn(async move {
                    super::state::tmux_agent_alive(&target, &key) == Some(true)
                        && crate::tmux::send_key(&session, "Escape")
                })
                .await;
            if pressed {
                return;
            }
            let _ = view.update(cx, |ws, cx| ws.factory_unpause(&run_id, attempt, tab_id, cx));
        })
        .detach();
    }

    /// `factory_pause` could not interrupt the agent: undo the pause, if the
    /// run is still paused on that attempt and tab.
    fn factory_unpause(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_on_attempt(run_id, attempt, tab_id) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        if !live.run.resume() {
            return;
        }
        self.save_factory_run(run_id, cx);
        cx.notify();
    }

    /// Resume run `run_id`'s paused stage: clear the pause and tell its
    /// agent to carry on, once it is confirmed running there.
    pub(crate) fn factory_resume(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let Some((prompt_path, result_path)) = attempt_paths(live) else {
            return;
        };
        if !live.run.resume() {
            return;
        }
        // The wait for a result starts again from now.
        live.idle_since = None;
        self.save_factory_run(run_id, cx);
        let text = resume_line(&result_path, &prompt_path);
        self.type_into_stage(run_id, text, false, window, cx);
        cx.notify();
    }

    /// Nudge run `run_id`'s running or stalled stage now, as the tick does
    /// after an agent sits idle: count it, and tell the agent where its
    /// result goes, once it is confirmed running there. A nudge that does
    /// not reach the agent is taken back (see `factory_agent_gone`).
    pub(crate) fn factory_nudge(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        if !self.factory_nudge_ready(run_id) {
            if let (Some((task, _)), Some(live)) =
                (self.factory_task(run_id), self.factory.runs.get(run_id))
            {
                let stage = run_stage(&live.run);
                self.set_note(format!(
                    "‘{task}’: the {stage} agent isn't idle, so it was not nudged; answer in its tab."
                ));
            }
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let Some((prompt_path, result_path)) = attempt_paths(live) else {
            return;
        };
        if !live.run.nudge() {
            return;
        }
        // The next wait starts after the nudge.
        live.idle_since = None;
        self.save_factory_run(run_id, cx);
        let text = nudge_line(&result_path, &prompt_path);
        self.type_into_stage(run_id, text, true, window, cx);
        cx.notify();
    }

    /// Whether run `run_id`'s stage agent may be nudged ([`nudge_ready`]).
    pub(crate) fn factory_nudge_ready(&self, run_id: &str) -> bool {
        let (Some(live), Some(kind)) = (
            self.factory.runs.get(run_id),
            self.factory_stage_agent(run_id),
        ) else {
            return false;
        };
        let state = live
            .run
            .current()
            .and_then(|a| a.tab_id)
            .and_then(|tab_id| self.agent_tab_state(&live.cwd, tab_id, &kind));
        nudge_ready(state, live.watch.still_for().is_some())
    }

    /// What this instance has seen of run `run_id`'s stage agent (see
    /// [`agent_watch`]); `None` for a run it does not drive or a stage with
    /// no agent tab.
    pub(crate) fn factory_agent_watch(&self, run_id: &str) -> Option<AgentWatch> {
        let live = self.factory.runs.get(run_id)?;
        agent_watch(
            live.held(),
            live.run.current().is_some_and(|a| a.tab_id.is_some()),
            live.seen_record,
            live.idle_since.map(|at| at.elapsed()),
        )
    }

    /// Whether run `run_id`'s stage agent can take a Pause's Escape now, for
    /// a run this instance drives (see [`pause_ready`]).
    pub(crate) fn factory_pause_ready(&self, run_id: &str) -> bool {
        self.factory
            .runs
            .get(run_id)
            .filter(|l| l.held())
            .is_some_and(|l| pause_ready(l.seen_record, l.typing_answer.as_deref()))
    }

    /// Whether a stage's agent can be paused: pressing its key needs tmux.
    pub(crate) fn factory_can_pause(&self) -> bool {
        self.has_tmux
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh_issue() -> worktrees::GithubIssueRef {
        worktrees::GithubIssueRef {
            repo: "o/r".into(),
            number: 5,
            url: "https://github.com/o/r/issues/5".into(),
            repo_dir: "/w/r".into(),
        }
    }

    fn pr_with(body: &str) -> forge::CreatePrRequest {
        forge::CreatePrRequest {
            branch: "feat".into(),
            title: "t".into(),
            body: body.into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        }
    }

    #[test]
    fn closes_goes_before_the_footer() {
        let req = with_closes(pr_with("b\n\n---\nOpened as a draft…"), &gh_issue());
        assert_eq!(req.body, "b\n\nCloses o/r#5\n\n---\nOpened as a draft…");
        // The last separator is the footer's, not one inside the body.
        let req = with_closes(pr_with("a\n\n---\nb\n\n---\nfoot"), &gh_issue());
        assert_eq!(req.body, "a\n\n---\nb\n\nCloses o/r#5\n\n---\nfoot");
        // No footer: appended.
        assert_eq!(with_closes(pr_with("b"), &gh_issue()).body, "b\n\nCloses o/r#5");
    }

    #[test]
    fn stack_items_do_not_close_the_issue() {
        let issue = gh_issue();
        let part = ItemPart { k: 1, n: 2, idea: "i".into(), below: None, plan_path: None };
        assert_eq!(closes_for(Some(&part), false, Some(&issue)), None);
        assert_eq!(closes_for(None, false, Some(&issue)), Some(&issue));
        assert_eq!(closes_for(None, false, None), None);
    }

    #[test]
    fn a_task_with_a_linear_ticket_does_not_close_its_issue() {
        // Linear wins, as for comments.
        assert_eq!(closes_for(None, true, Some(&gh_issue())), None);
    }

    #[test]
    fn github_event_is_taken_once() {
        let mut posted = Vec::new();
        let event = ::linear::Event::PrOpened("https://github.com/o/r/pull/1".into());
        assert!(super::super::linear::take_event(&mut posted, &event));
        assert!(!super::super::linear::take_event(&mut posted, &event));
    }

    // R7: a factory job runs nothing in a worktree whose `commondir` was
    // pointed at a planted repository, and says so with the fixed note.
    #[test]
    fn a_redirected_worktree_is_neither_pushed_nor_rebased() {
        use super::super::factory_link::tests::{git, Fixture};
        let f = Fixture::new();
        let link = std::sync::Arc::new(f.link());
        let req = forge::CreatePrRequest {
            branch: "feat".into(),
            title: "t".into(),
            body: "b".into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        };
        let note = format!(
            "the worktree's git link points somewhere else ({}); check {} and Retry",
            f.evil.join(".git").display(),
            f.wt.join(".git").display()
        );
        let remote_main = git(&f.remote, &["rev-parse", "main"]);
        // Control: an untouched worktree catches up as usual.
        let synced = link.guard(|| {
            let git = GitWorktrees::new(linked(&link, false));
            let net = DeadlineRunner::new().linked(link.clone());
            sync_base(&git, &net, &f.wt, "origin", "origin/main", None, None, false)
        });
        assert!(synced.is_ok(), "{synced:?}");
        f.redirect();
        let pushed = link.guard(|| {
            let runner = linked(&link, false);
            push_and_open(&runner, runner.inner(), &f.wt, &req, None)
        });
        assert_eq!(pushed, Err(note.clone()));
        let rebased = link.guard(|| {
            let git = GitWorktrees::new(linked(&link, false));
            let net = DeadlineRunner::new().linked(link.clone());
            sync_base(&git, &net, &f.wt, "origin", "origin/main", None, None, false)
        });
        assert_eq!(rebased.map(|_| ()), Err(note));
        // A link changed while a job runs: each command is refused even
        // past the job's first check.
        let git = GitWorktrees::new(linked(&link, false));
        let net = DeadlineRunner::new().linked(link.clone());
        assert!(sync_base(&git, &net, &f.wt, "origin", "origin/main", None, None, false).is_err());
        let refused = restack(&git, &net, &GhCli::with_runner(net.clone()), &f.wt, "feat", &[]);
        assert!(refused.is_err());
        assert!(!f.marker.exists(), "a planted hook ran");
        assert_eq!(git_rev(&f.remote, "main"), remote_main);
        assert!(git_rev(&f.remote, "feat").is_empty(), "nothing was pushed");
    }

    fn git_rev(dir: &Path, rev: &str) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--verify", "--quiet", rev])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    use std::path::Path;
    use std::time::Duration;

    fn user_bp() -> Blueprint {
        Blueprint::parse(
            "blueprint:\n  name: mine\n  start:\n    to: build\n  stages:\n    build:\n      worker: builder\n      prompt: Build it.\n      to: end\n",
            &|_| Err(std::io::Error::other("no files")),
        )
        .unwrap()
    }

    #[test]
    fn a_stalled_run_resumes_once_its_agent_works() {
        // The user answered the trust prompt: the agent is working.
        assert!(stalled_agent_back(true, Some(AgentState::Running)));
        // Still at the prompt, idle, or gone: the run stays parked.
        assert!(!stalled_agent_back(true, None));
        assert!(!stalled_agent_back(true, Some(AgentState::Idle)));
        assert!(!stalled_agent_back(true, Some(AgentState::Waiting)));
        assert!(!stalled_agent_back(false, Some(AgentState::Running)));
    }

    #[test]
    fn approval_rows_list_agent_stages_with_their_marks() {
        assert_eq!(
            approval_rows(&Blueprint::builtin()),
            vec![
                ("triage".to_string(), false),
                ("spec".to_string(), true),
                ("implement".to_string(), false),
                ("plan".to_string(), true),
                ("verify".to_string(), false)
            ]
        );
    }

    #[test]
    fn new_task_says_next_on_a_factory_runs_first_step_only() {
        use NewTaskPrimary::{Create, Next};
        use NewTaskStep::{Details, Workflow};
        assert_eq!(new_task_primary(Details, true), Next);
        assert_eq!(new_task_primary(Workflow, true), Create);
        // A plain task keeps one screen.
        assert_eq!(new_task_primary(Details, false), Create);
        assert_eq!(new_task_primary(Workflow, false), Create);
        assert_eq!(shown_new_task_step(Workflow, false), Details);
        assert_eq!(shown_new_task_step(Workflow, true), Workflow);
    }

    #[test]
    fn next_goes_on_unless_stopped_and_back_returns() {
        use NewTaskStep::{Details, Workflow};
        assert_eq!(new_task_step_after_next(Details, false), Workflow);
        assert_eq!(new_task_step_after_next(Details, true), Details);
        assert_eq!(new_task_step_back(Workflow), Details);
        assert_eq!(new_task_step_back(Details), Details);
        assert_eq!(NewTaskStep::default(), Details);
    }

    #[test]
    fn a_refused_submit_keeps_the_dialogs_approvals() {
        let mut marks = BTreeMap::from([("spec".to_string(), true)]);
        assert_eq!(take_submit_approvals(true, "", &mut marks), None);
        assert_eq!(marks.len(), 1);
        let taken = take_submit_approvals(true, "do it", &mut marks).unwrap();
        assert_eq!(taken.get("spec"), Some(&true));
        assert!(marks.is_empty());
    }

    #[test]
    fn split_stage_approval_is_locked_on() {
        let bp = Blueprint::builtin();
        assert!(approval_locked(&bp, "plan"));
        assert!(!approval_locked(&bp, "spec"));
        assert!(!approval_locked(&bp, "nowhere"));
        // Whatever the ticks said, the plan waits for the owner.
        let mut marks = BTreeMap::from([("plan".to_string(), false), ("spec".to_string(), false)]);
        lock_split_approvals(&bp, &mut marks);
        assert_eq!(marks.get("plan"), Some(&true));
        assert_eq!(marks.get("spec"), Some(&false));
        let mut none = BTreeMap::new();
        lock_split_approvals(&bp, &mut none);
        assert_eq!(none, BTreeMap::from([("plan".to_string(), true)]));
    }

    #[test]
    fn approval_rows_leave_out_foreman_stages() {
        let bp = Blueprint::parse(
            "blueprint:\n  name: mine\n  worker: boss\n  start:\n    to: build\n  stages:\n    build:\n      worker: builder\n      approval: true\n      prompt: Build it.\n      to: wrap\n    wrap:\n      worker: boss\n      prompt: Wrap up.\n      to: end\n",
            &|_| Err(std::io::Error::other("no files")),
        )
        .unwrap();
        assert_eq!(approval_rows(&bp), vec![("build".to_string(), true)]);
    }

    fn m1_run() -> Run {
        Run::start("run-1", "t1", "x", &Blueprint::builtin(), BTreeMap::new(), "1").0
    }

    fn failed_run(dir: &Path) -> Run {
        let mut run = m1_run();
        run.state = RunState::Failed {
            stage: "monitor_ci".into(),
            reason: "the PR has merge conflicts".into(),
        };
        run.attempts.push(::factory::StageAttempt {
            stage: "monitor_ci".into(),
            attempt: 1,
            started_at: "1".into(),
            finished_at: Some("2".into()),
            inputs: BTreeMap::new(),
            result: Some(::factory::StageResult::Fail {
                reason: "the PR has merge conflicts".into(),
            }),
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: Vec::new(),
            review_answers: Vec::new(),
            verified_change: None,
            switch: None,
        });
        ::factory::save_run(dir, &run).unwrap();
        run
    }

    #[test]
    fn a_failed_run_is_marked_done_on_disk_keeping_its_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let before = failed_run(dir.path());
        let got = mark_done_on_disk(dir.path(), &before.id, &Blueprint::builtin(), "1800000000").unwrap();
        assert_eq!(got, DiskMarkDone::Marked);
        let after = ::factory::load_runs(dir.path()).into_iter().find(|r| r.id == before.id).unwrap();
        assert_eq!(after.state, RunState::Completed);
        assert!(after.marked_done_at.is_some());
        let last = after.attempts.last().unwrap();
        assert_eq!(last.result, before.attempts.last().unwrap().result);
        assert_eq!(last.finished_at.as_deref(), Some("2"));
        // Done once: a second mark changes nothing.
        let again = mark_done_on_disk(dir.path(), &before.id, &Blueprint::builtin(), "1800000100").unwrap();
        assert_eq!(again, DiskMarkDone::Unchanged);
        let still = ::factory::load_runs(dir.path()).into_iter().find(|r| r.id == before.id).unwrap();
        assert_eq!(still, after);
    }

    #[test]
    fn a_leased_run_is_not_marked_done_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let before = failed_run(dir.path());
        let _held = ::factory::lease_run(dir.path(), &before.id).unwrap().unwrap();
        let got = mark_done_on_disk(dir.path(), &before.id, &Blueprint::builtin(), "1800000000").unwrap();
        assert_eq!(got, DiskMarkDone::Elsewhere);
        let after = ::factory::load_runs(dir.path()).into_iter().find(|r| r.id == before.id).unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn a_missing_run_is_not_created_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let got = mark_done_on_disk(dir.path(), "nope", &Blueprint::builtin(), "1").unwrap();
        assert_eq!(got, DiskMarkDone::Unchanged);
        assert!(!dir.path().join("nope").exists());
    }

    #[test]
    fn a_run_keeps_its_snapshot_after_the_user_blueprint_changes() {
        let dir = tempfile::tempdir().unwrap();
        ::factory::save_blueprint_snapshot(dir.path(), "run-1", &Blueprint::builtin()).unwrap();
        let mut run = m1_run();
        let (bp, note) = run_blueprint(dir.path(), &mut run, &user_bp()).unwrap();
        assert_eq!(bp, Blueprint::builtin());
        assert_eq!(note, None);
        assert!(!run.snapshot_late);
    }

    #[test]
    fn an_m1_run_gets_a_snapshot_on_first_load_and_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let mut run = m1_run();
        let (_, note) = run_blueprint(dir.path(), &mut run, &Blueprint::builtin()).unwrap();
        assert_eq!(note.as_deref(), Some("workflow saved when this run was reloaded"));
        assert!(run.snapshot_late);
        assert!(::factory::load_blueprint_snapshot(dir.path(), &run.id).unwrap().is_some());
        // Reloaded again: the snapshot is there, the note stays, and the
        // snapshot (not the changed current blueprint) is followed.
        let (bp, note) = run_blueprint(dir.path(), &mut run, &user_bp()).unwrap();
        assert_eq!(bp, Blueprint::builtin());
        assert_eq!(note.as_deref(), Some("workflow saved when this run was reloaded"));
    }

    #[test]
    fn a_broken_snapshot_fails_the_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("run-1")).unwrap();
        std::fs::write(dir.path().join("run-1").join("blueprint.yaml"), "blueprint: [not, a, map").unwrap();
        let mut run = m1_run();
        let reason = run_blueprint(dir.path(), &mut run, &Blueprint::builtin()).unwrap_err();
        assert!(reason.starts_with("the run's saved workflow could not be read"), "{reason}");
    }

    #[test]
    fn a_run_with_a_broken_snapshot_is_marked_and_failed_on_load() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("run-1")).unwrap();
        std::fs::write(dir.path().join("run-1").join("blueprint.yaml"), "blueprint: [not, a, map").unwrap();
        let lease = ::factory::lease_run(dir.path(), "run-1").unwrap();
        let (live, _) = adopt_run(dir.path(), "t".into(), m1_run(), PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2");
        assert!(live.blueprint_broken);
        assert!(matches!(&live.run.state, RunState::Failed { reason, .. } if reason.starts_with("the run's saved workflow could not be read")));
        let saved = ::factory::load_runs(dir.path());
        assert!(matches!(saved[0].state, RunState::Failed { .. }));
        assert_eq!(
            broken_workflow_note("T"),
            "‘T’: this run's saved workflow could not be read, so it cannot go on. Start a new run."
        );
        // A readable (or missing) snapshot is not marked.
        let ok = tempfile::tempdir().unwrap();
        let lease = ::factory::lease_run(ok.path(), "run-1").unwrap();
        let (live, _) = adopt_run(ok.path(), "t".into(), m1_run(), PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2");
        assert!(!live.blueprint_broken);
    }

    #[test]
    fn a_finished_run_with_a_broken_snapshot_is_only_marked() {
        for state in [
            RunState::Completed,
            RunState::Failed { stage: "triage".into(), reason: "the agent gave up".into() },
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("run-1")).unwrap();
            std::fs::write(dir.path().join("run-1").join("blueprint.yaml"), "blueprint: [not, a, map").unwrap();
            let mut run = m1_run();
            run.state = state.clone();
            let lease = ::factory::lease_run(dir.path(), "run-1").unwrap();
            let (live, _) = adopt_run(dir.path(), "t".into(), run, PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2");
            assert!(live.blueprint_broken);
            assert_eq!(live.run.state, state);
            // Nothing was rewritten.
            assert!(::factory::load_runs(dir.path()).is_empty());
        }
    }

    fn at(stamp: &str) -> chrono::DateTime<chrono::Utc> {
        stamp.parse().unwrap()
    }

    /// The tick of a limited run whose limit this session has just seen
    /// due, its tab open and its screen read as `screen`.
    fn due(screen: Option<ResetScreen>) -> LimitView {
        LimitView {
            probed: false,
            back: false,
            busy: false,
            due_for: Some(Duration::ZERO),
            tab_open: true,
            gone: false,
            picked: None,
            screen,
            signal: None,
            still_for: Some(WAITING_SETTLE),
            moved: false,
            slot_free: true,
        }
    }

    fn line(text: &str) -> LimitDecision {
        LimitDecision::Send(LimitSend::Line(text.into()))
    }

    /// A loaded, leased run of task `task` in `state`, its attempt in tab 3.
    fn leased(dir: &Path, task: &str, state: RunState) -> LiveRun {
        let lease = ::factory::lease_run(dir, "run-1").unwrap();
        let mut run = m1_run();
        run.task_id = task.into();
        run.current_mut().unwrap().tab_id = Some(3);
        run.state = state;
        adopt_run(dir, "t".into(), run, PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2").0
    }

    fn limited_on(agent: &str, until: &str) -> RunState {
        RunState::Limited {
            stage: "triage".into(),
            agent: agent.into(),
            until: until.into(),
        }
    }

    #[test]
    fn continue_at_the_reset_types_continue() {
        let until = "2026-11-29T15:00:00Z";
        // A minute after the reset, not before.
        assert_eq!(limit_due(until, at("2026-11-29T15:00:59Z")), None);
        assert_eq!(limit_due(until, at("2026-11-29T15:01:00Z")), Some(Duration::ZERO));
        assert_eq!(limit_due(until, at("2026-11-29T15:03:00Z")), Some(Duration::from_secs(120)));
        // An unreadable reset is due at once.
        assert_eq!(limit_due("soon", at("2026-11-29T15:00:00Z")), Some(Duration::ZERO));
        // No menu on screen: `continue` and Enter, as a nudge types.
        let plain = due(Some(ResetScreen::Plain));
        assert_eq!(limit_decision(&plain), line("continue"));
        // Before the reset it waits.
        let early = LimitView { due_for: None, ..plain.clone() };
        assert_eq!(limit_decision(&early), LimitDecision::Wait);
        // A result its agent wrote meanwhile is applied, due or not.
        assert_eq!(limit_decision(&LimitView { probed: true, ..early }), LimitDecision::Apply);
        // Nothing is sent twice while keys are on their way.
        assert_eq!(limit_decision(&LimitView { busy: true, ..plain.clone() }), LimitDecision::Wait);
        // A limit menu: its option's number; none that waits: a park.
        assert_eq!(
            limit_decision(&due(Some(ResetScreen::Pick(2)))),
            LimitDecision::Send(LimitSend::Pick(2))
        );
        assert_eq!(limit_decision(&due(Some(ResetScreen::NoFit))), LimitDecision::ParkLimit);
        // A prompt shown since: the run parks on it, with nothing typed.
        assert_eq!(
            limit_decision(&due(Some(ResetScreen::Stopped(StopCause::Login)))),
            LimitDecision::Stopped(StopCause::Login)
        );
        // Its tab or agent gone: a fresh attempt, whatever the screen.
        assert_eq!(limit_decision(&LimitView { tab_open: false, ..due(None) }), LimitDecision::Fresh);
        assert_eq!(limit_decision(&LimitView { gone: true, ..plain }), LimitDecision::Fresh);
        // `continue` sent: the run is running again.
        let mut wait = LimitWait::default();
        let sent = LimitSend::Line("continue".into());
        assert_eq!(limit_outcome(&mut wait, &sent, Some(true), Instant::now()), LimitOutcome::Continue);
    }

    /// A limited run's tick after a restart, its tab read `text` at `at`
    /// while its agent reports `signal`: what the limited tick does, its
    /// watch fed as production feeds it.
    fn reloaded_tick(
        watch: &mut ScreenWatch,
        signal: Option<AgentState>,
        text: &str,
        at: Instant,
    ) -> LimitDecision {
        let kind = AgentKind::Codex;
        let read = ScreenRead {
            text,
            at,
            counts: screen_counts(&kind, text),
        };
        watch.observe(3, signal, None, Some(read), at);
        let screen = reset_screen(&kind, text, chrono::Utc::now(), watch.baseline());
        limit_decision(&LimitView {
            signal,
            still_for: watch.still_for(),
            moved: watch.moved(),
            ..due(Some(screen))
        })
    }

    #[test]
    fn an_agent_continued_while_the_app_was_closed_is_not_typed_into() {
        // Codex's limit is still on its screen, and it works: the owner
        // typed `continue` while openOrchestra was closed.
        let limit = "■ You've hit your usage limit. Try again at 3:05 PM.\n";
        // No signal yet: its record has not been read since the restart.
        for signal in [Some(AgentState::Running), Some(AgentState::Unknown), None] {
            let mut watch = ScreenWatch::loaded();
            let t0 = Instant::now();
            // The first read after the restart: not known to move yet.
            let first = format!("{limit}• Working (1s)\n› ");
            assert_eq!(reloaded_tick(&mut watch, signal, &first, t0), LimitDecision::Wait);
            // The next read differs: it is at work, and nothing is typed.
            let t1 = t0 + Duration::from_secs(2);
            let next = format!("{limit}• Working (3s)\n› ");
            assert_eq!(
                reloaded_tick(&mut watch, signal, &next, t1),
                LimitDecision::Continue,
                "{signal:?}"
            );
        }
    }

    #[test]
    fn a_still_codex_at_its_limit_is_typed_continue_though_it_reports_running() {
        // Codex keeps "running" at its limit; its screen holds still.
        let screen = "■ You've hit your usage limit. Try again at 3:05 PM.\n\n› Ask Codex to do anything";
        let mut watch = ScreenWatch::loaded();
        let t0 = Instant::now();
        let running = Some(AgentState::Running);
        assert_eq!(reloaded_tick(&mut watch, running, screen, t0), LimitDecision::Wait);
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(reloaded_tick(&mut watch, running, screen, t1), LimitDecision::Wait);
        let t2 = t0 + WAITING_SETTLE;
        assert_eq!(reloaded_tick(&mut watch, running, screen, t2), line("continue"));
        // Idle, it is typed to at once.
        let mut watch = ScreenWatch::loaded();
        assert_eq!(reloaded_tick(&mut watch, Some(AgentState::Idle), screen, t0), line("continue"));
    }

    #[test]
    fn a_limited_agent_showing_nothing_known_is_typed_to_only_when_idle() {
        let unmatched = |signal| LimitView {
            signal,
            ..due(Some(ResetScreen::Unmatched))
        };
        assert_eq!(limit_decision(&unmatched(Some(AgentState::Idle))), line("continue"));
        assert_eq!(limit_decision(&unmatched(None)), line("continue"));
        for working in [AgentState::Running, AgentState::Unknown, AgentState::Waiting] {
            assert_eq!(limit_decision(&unmatched(Some(working))), LimitDecision::Continue);
        }
        // A menu option's Enter, too, goes only into a screen holding still.
        let moving = LimitView {
            signal: Some(AgentState::Running),
            still_for: Some(Duration::ZERO),
            moved: true,
            picked: Some((2, Duration::from_secs(1))),
            ..due(Some(ResetScreen::Pick(2)))
        };
        assert_eq!(limit_decision(&moving), LimitDecision::Continue);
        // And nothing is sent while the cap is full.
        let full = LimitView {
            slot_free: false,
            ..due(Some(ResetScreen::Plain))
        };
        assert_eq!(limit_decision(&full), LimitDecision::Wait);
        let unread = LimitView {
            slot_free: false,
            due_for: Some(LIMIT_READ_WAIT),
            ..due(None)
        };
        assert_eq!(limit_decision(&unread), LimitDecision::Wait);
    }

    #[test]
    fn a_menu_option_is_typed_then_entered_only_while_still_shown() {
        // The digit goes without Enter, and is kept with when it was sent.
        let mut wait = LimitWait {
            busy: true,
            ..LimitWait::default()
        };
        let sent_at = Instant::now();
        assert_eq!(
            limit_outcome(&mut wait, &LimitSend::Pick(2), Some(true), sent_at),
            LimitOutcome::Picked(2)
        );
        assert_eq!((wait.picked, wait.busy), (Some((2, sent_at)), false));
        let picked = |screen| LimitView {
            picked: Some((2, Duration::from_secs(1))),
            ..due(screen)
        };
        // The same menu still shows: it takes one Enter, which continues it.
        assert_eq!(
            limit_decision(&picked(Some(ResetScreen::Pick(2)))),
            LimitDecision::Send(LimitSend::Enter)
        );
        assert_eq!(
            limit_outcome(&mut wait, &LimitSend::Enter, Some(true), Instant::now()),
            LimitOutcome::Continue
        );
        // The menu took the digit: the run continues, typing nothing more.
        assert_eq!(limit_decision(&picked(Some(ResetScreen::Plain))), LimitDecision::Continue);
        // No read since the digit: wait for one, then go on.
        assert_eq!(limit_decision(&picked(None)), LimitDecision::Wait);
        let long = LimitView {
            picked: Some((2, LIMIT_READ_WAIT)),
            ..due(None)
        };
        assert_eq!(limit_decision(&long), LimitDecision::Continue);
    }

    #[test]
    fn an_agent_the_owner_continued_is_not_typed_into() {
        // Its record changed after the limit, and it runs: continued, with
        // nothing typed, due or not.
        let back = LimitView {
            back: true,
            ..due(Some(ResetScreen::Plain))
        };
        assert_eq!(limit_decision(&back), LimitDecision::Continue);
        assert_eq!(limit_decision(&LimitView { due_for: None, ..back }), LimitDecision::Continue);
        // The record's stamp at the limit is the one compared.
        let (t0, t1) = (Instant::now(), Instant::now() + Duration::from_secs(5));
        let mut watch = ScreenWatch::default();
        watch.observe(3, Some(AgentState::Idle), Some(t0), None, t0);
        watch.parked();
        assert!(!watch.back_from_park(true, Some(t0)));
        assert!(watch.back_from_park(true, Some(t1)));
        // A plain running signal is not enough after a restart: the first
        // stamp seen is the limit's.
        let mut reloaded = ScreenWatch::loaded();
        assert!(!reloaded.back_from_park(true, Some(t0)));
        assert!(reloaded.back_from_park(true, Some(t1)));
        // And a changed record of an agent that is not running is not back.
        assert!(!stalled_agent_back(true, Some(AgentState::Waiting)));
        assert!(!limit_back(true, true, Some(AgentState::Waiting)));
        assert!(!limit_back(true, true, Some(AgentState::Idle)));
        // One whose state this build does not know is, once its record
        // changed; never on its signal alone.
        assert!(limit_back(true, true, Some(AgentState::Unknown)));
        assert!(!limit_back(false, true, Some(AgentState::Unknown)));
        assert!(limit_back(true, true, Some(AgentState::Running)));
        assert!(!limit_back(true, false, Some(AgentState::Running)));
    }

    #[test]
    fn restack_waits_on_a_limited_run_whose_tab_is_open() {
        let mut run = m1_run();
        run.state = limited_on("claude-code", "2026-11-29T15:00:00Z");
        // Its agent continues at the reset, or when the owner types to it.
        assert!(restack_waits_on(&run, true));
        assert!(!restack_waits_on(&run, false));
        // As a stalled run's does.
        run.state = RunState::NeedsYou {
            stage: "triage".into(),
            question: "The triage agent exited.".into(),
        };
        assert!(run.is_stalled());
        assert!(restack_waits_on(&run, true));
        assert!(!restack_waits_on(&run, false));
        // A failed or finished one does not.
        run.state = RunState::Failed {
            stage: "triage".into(),
            reason: "no".into(),
        };
        assert!(!restack_waits_on(&run, true));
    }

    #[test]
    fn keep_awake_follows_pending_runs() {
        let in_state = |state: RunState| {
            let mut run = m1_run();
            run.state = state;
            run
        };
        let running = in_state(RunState::Running { stage: "implement".into() });
        let queued = in_state(RunState::Queued { since: "1".into() });
        let limited = in_state(limited_on("codex", "2026-11-29T15:00:00Z"));
        // Running, queued and waiting out a limit are pending.
        for pending in [&running, &queued, &limited] {
            assert!(factory_wants_awake([pending]), "{:?}", pending.state);
        }
        // Waiting on the owner, held, split or finished are not.
        for idle in [
            RunState::AwaitingApproval { stage: "plan".into() },
            RunState::NeedsYou { stage: "plan".into(), question: "q".into() },
            RunState::Failed { stage: "plan".into(), reason: "r".into() },
            RunState::Completed,
            RunState::Held { on: 1 },
            RunState::Split { items: 2 },
        ] {
            assert!(!factory_wants_awake([&in_state(idle.clone())]), "{idle:?}");
        }
        assert!(!factory_wants_awake([]));
        // One pending run among finished ones keeps it held; the last to
        // finish lets it go.
        let done = in_state(RunState::Completed);
        assert!(factory_wants_awake([&done, &limited, &done]));
        assert!(!factory_wants_awake([&done, &done]));
    }

    #[test]
    fn a_nudge_or_correction_that_fails_to_send_is_retried_then_parked() {
        let mut slot = None;
        // The first failure is kept for the next tick, and sent once.
        assert_eq!(send_failed(&mut slot, "nudge".into(), true, 2), SendFailed::Retry);
        assert_eq!(resend_due(&mut slot, true, 2, IDLE, true), Some(("nudge".to_string(), true)));
        // While that second send is out, nothing is sent again.
        assert_eq!(resend_due(&mut slot, true, 2, IDLE, true), None);
        // It failed again: the run parks, with the fixed copy.
        assert_eq!(send_failed(&mut slot, "nudge".into(), true, 2), SendFailed::Park);
        assert_eq!(slot, None);
        assert_eq!(
            type_failed_note("implement", SEND_FAILED),
            "couldn't type into the implement tab (tmux did not take the keys); open it and Retry"
        );
        // A correction's first failure is sent again once, not as a nudge.
        let mut slot = None;
        assert_eq!(send_failed(&mut slot, "fix it".into(), false, 2), SendFailed::Retry);
        assert_eq!(resend_due(&mut slot, true, 2, IDLE, true), Some(("fix it".to_string(), false)));
        // A run that stopped running, or moved to another attempt, drops it.
        let mut slot = None;
        send_failed(&mut slot, "fix it".into(), false, 2);
        assert_eq!(resend_due(&mut slot, false, 2, IDLE, true), None);
        assert_eq!(slot, None);
        send_failed(&mut slot, "fix it".into(), false, 2);
        assert_eq!(resend_due(&mut slot, true, 3, IDLE, true), None);
        assert_eq!(slot, None);
        // A failure on a later attempt starts over rather than parking.
        send_failed(&mut slot, "a".into(), false, 2);
        assert_eq!(send_failed(&mut slot, "b".into(), false, 3), SendFailed::Retry);
    }

    const IDLE: Option<AgentState> = Some(AgentState::Idle);

    #[test]
    fn a_resend_waits_for_an_agent_it_may_type_to() {
        let waiting = Some(AgentState::Waiting);
        let running = Some(AgentState::Running);
        // A nudge goes again only to an idle agent whose screen is read.
        let mut slot = None;
        send_failed(&mut slot, "nudge".into(), true, 2);
        for (state, readable) in [(waiting, true), (running, true), (None, true), (IDLE, false)] {
            assert_eq!(resend_due(&mut slot, true, 2, state, readable), None, "{state:?} {readable}");
        }
        // Held, not dropped: it goes once the agent is idle again.
        assert_eq!(resend_due(&mut slot, true, 2, IDLE, true), Some(("nudge".to_string(), true)));
        // Any line is held while the agent waits on a prompt or menu, which
        // it could answer.
        let mut slot = None;
        send_failed(&mut slot, "fix it".into(), false, 2);
        assert_eq!(resend_due(&mut slot, true, 2, waiting, true), None);
        assert_eq!(resend_due(&mut slot, true, 2, running, false), Some(("fix it".to_string(), false)));
    }

    #[test]
    fn a_failed_send_is_tried_once_more_then_parks() {
        let mut wait = LimitWait::default();
        let sent = LimitSend::Line("continue".into());
        // Not confirmed: once more on a later tick, then a park.
        assert_eq!(limit_outcome(&mut wait, &sent, None, Instant::now()), LimitOutcome::Retry);
        assert_eq!(limit_outcome(&mut wait, &sent, None, Instant::now()), LimitOutcome::ParkUntyped);
        assert_eq!(
            type_failed_note("implement", "its agent could not be reached"),
            "couldn't type into the implement tab (its agent could not be reached); open it and Retry"
        );
        // Only an agent seen gone starts over.
        let mut wait = LimitWait::default();
        assert_eq!(limit_outcome(&mut wait, &sent, Some(false), Instant::now()), LimitOutcome::Fresh);
    }

    #[test]
    fn a_third_limit_in_a_row_parks() {
        let codex = AgentKind::Codex;
        let mut run = m1_run();
        let until = "2026-11-29T15:00:00Z";
        // The first limit waits.
        assert_eq!(limit_or_park(&mut run, &codex, until, "2026-11-29T10:00:00Z"), None);
        assert!(matches!(run.state, RunState::Limited { ref agent, .. } if agent == "codex"));
        // Limited again with no result since the continue: it waits once
        // more, though the limit was seen 19 minutes on (a quiet agent's
        // screen is read only after 10).
        run.continue_after_limit("2026-11-29T15:01:00Z");
        assert_eq!(limit_or_park(&mut run, &codex, until, "2026-11-29T15:20:00Z"), None);
        assert_eq!(run.limit_streak, 2);
        // The third in a row parks, still running: the caller parks it.
        run.continue_after_limit("2026-11-29T15:21:00Z");
        assert_eq!(
            limit_or_park(&mut run, &codex, until, "2026-11-29T16:30:00Z").as_deref(),
            Some("Codex is still at its usage limit")
        );
        assert!(matches!(run.state, RunState::Running { .. }));
        // A result between limits starts the row again.
        let mut run = m1_run();
        limit_or_park(&mut run, &codex, until, "2026-11-29T10:00:00Z");
        run.continue_after_limit("2026-11-29T15:01:00Z");
        limit_or_park(&mut run, &codex, until, "2026-11-29T15:02:00Z");
        run.continue_after_limit("2026-11-29T15:03:00Z");
        run.apply_unreadable("not json", "3");
        assert_eq!(limit_or_park(&mut run, &codex, until, "2026-11-29T15:04:00Z"), None);
        assert_eq!(run.limit_streak, 1);
    }

    #[test]
    fn a_far_limit_switches_and_a_near_one_is_waited_out() {
        let (codex, claude) = (AgentKind::Codex, AgentKind::ClaudeCode);
        let bp = Blueprint::builtin();
        let others = ["claude-code", "codex"];
        let now = "2026-11-29T10:00:00Z";
        // Hours off, or no reset shown: the stage moves to Claude Code.
        let mut run = m1_run();
        let far = "2026-11-29T15:00:00Z";
        assert_eq!(run.limit_switch("codex", Some(far), now, &others).as_deref(), Some("claude-code"));
        assert_eq!(run.limit_switch("codex", None, now, &others).as_deref(), Some("claude-code"));
        // 20 minutes off: waited out, as before.
        let near = "2026-11-29T10:20:00Z";
        assert_eq!(run.limit_switch("codex", Some(near), now, &others), None);
        assert_eq!(limit_or_park(&mut run, &codex, near, now), None);
        assert!(matches!(run.state, RunState::Limited { .. }));
        // No other agent: waited out, then parked, as before.
        let mut run = m1_run();
        for at in ["2026-11-29T10:00:00Z", "2026-11-29T15:02:00Z"] {
            assert_eq!(run.limit_switch("codex", None, at, &["codex"]), None);
            assert_eq!(limit_or_park(&mut run, &codex, far, at), None);
            run.continue_after_limit(at);
        }
        assert_eq!(run.limit_switch("codex", None, now, &[]), None);
        assert_eq!(
            limit_or_park(&mut run, &codex, far, now).as_deref(),
            Some("Codex is still at its usage limit")
        );
        // Moved to Claude Code, which hits a far limit too: no switch back
        // to Codex; Claude Code's limit is waited out, then parks.
        let mut run = m1_run();
        let stage = run_stage(&run);
        run.switch_agent(&bp, "codex", "claude-code", "2");
        assert_eq!(run_stage(&run), stage);
        assert_eq!(run.limit_switch("claude-code", None, now, &others), None);
        limit_or_park(&mut run, &claude, far, now);
        run.continue_after_limit(now);
        limit_or_park(&mut run, &claude, far, now);
        run.continue_after_limit(now);
        assert_eq!(
            limit_or_park(&mut run, &claude, far, now).as_deref(),
            Some("Claude Code is still at its usage limit")
        );
    }

    #[test]
    fn a_limit_switches_only_to_agents_the_factory_can_start() {
        let all = |_: &AgentKind| true;
        let never = |_: &AgentKind| false;
        let none = std::collections::HashSet::new();
        let mut bp = ready_pr();
        assert_eq!(
            switch_agents_with(&bp, &all, &never, &none, &all),
            ["claude-code", "codex", "pi"]
        );
        // Not installed, run with a custom launch command, or held by
        // another run (at its limit, or parked as not signed in).
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        assert_eq!(switch_agents_with(&bp, &no_codex, &never, &none, &all), ["claude-code", "pi"]);
        let custom_claude = |k: &AgentKind| *k == AgentKind::ClaudeCode;
        assert_eq!(switch_agents_with(&bp, &all, &custom_claude, &none, &all), ["codex", "pi"]);
        let held: std::collections::HashSet<String> = ["codex".to_string()].into();
        assert_eq!(switch_agents_with(&bp, &all, &never, &held, &all), ["claude-code", "pi"]);
        // An unattended workflow takes only agents with an unattended mode.
        let no_pi = |k: &AgentKind| *k != AgentKind::Pi;
        assert_eq!(switch_agents_with(&bp, &all, &never, &none, &no_pi).len(), 3);
        ::factory::edit::set_permissions(&mut bp, ::factory::Permissions::Unattended);
        assert_eq!(switch_agents_with(&bp, &all, &never, &none, &no_pi), ["claude-code", "codex"]);
    }

    #[test]
    fn a_switched_attempt_runs_on_the_agent_it_moved_to() {
        let claude = AgentKind::ClaudeCode;
        // self_review runs on the other agent: Codex, on a Claude Code task.
        let bp = ready_pr();
        let mut run = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), "1").0;
        let mut a = run.current().unwrap().clone();
        a.stage = "self_review".into();
        assert_eq!(attempt_agent(&bp, &a, &claude), AgentKind::Codex);
        a.switch = Some(::factory::AgentSwitch {
            from: "codex".into(),
            to: "claude-code".into(),
        });
        a.tab_id = Some(7);
        assert_eq!(attempt_agent(&bp, &a, &claude), claude);
        // Its tab is titled for it, and a queued run resuming it launches it.
        run.attempts = vec![a];
        run.state = RunState::Queued { since: "2".into() };
        assert_eq!(queued_agent(&run, &bp, &claude).as_deref(), Some("claude-code"));
        assert_eq!(
            stage_tab_titles(&run, &bp, &claude),
            vec![(7, stage_tab_title("Claude", "self_review", attempt_tab_finished(&run, 0)))]
        );
        // The note the switch shows.
        assert_eq!(
            limit_switch_note("Fix login", "self_review", &AgentKind::Codex, &claude),
            "‘Fix login’: self_review switched to Claude Code. Codex is at its usage limit."
        );
    }

    #[test]
    fn a_limit_past_its_reset_continues_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let until = "2026-11-29T06:00:00Z";
        let mut live = leased(dir.path(), "t1", limited_on("claude-code", until));
        // Still waiting out its limit, not parked as interrupted, and the
        // tick takes it.
        assert_eq!(live.run.state, limited_on("claude-code", until));
        assert!(ticks(&live));
        // Its reset passed hours ago, while the app was closed: the read
        // wait counts from this first tick, whose capture is not in yet.
        let (now, t0) = (at("2026-11-29T09:00:00Z"), Instant::now());
        let due_for = limit_due_for(&mut live.limit, until, now, t0);
        assert_eq!(due_for, Some(Duration::ZERO));
        let first = LimitView { due_for, ..due(None) };
        assert_eq!(limit_decision(&first), LimitDecision::Wait);
        // A second on, the capture lands: `continue`.
        let t1 = t0 + Duration::from_secs(1);
        let due_for = limit_due_for(&mut live.limit, until, now, t1);
        assert_eq!(due_for, Some(Duration::from_secs(1)));
        let read = LimitView {
            due_for,
            ..due(Some(ResetScreen::Plain))
        };
        assert_eq!(limit_decision(&read), line("continue"));
        // Never readable: its agent is checked, and its tmux session gone
        // (seen as `Some(false)`), it starts over in a fresh attempt.
        let due_for = limit_due_for(&mut live.limit, until, now, t0 + LIMIT_READ_WAIT);
        let unread = LimitView { due_for, ..due(None) };
        assert_eq!(limit_decision(&unread), LimitDecision::Send(LimitSend::Check));
        let check = LimitSend::Check;
        assert_eq!(limit_outcome(&mut live.limit, &check, Some(false), t1), LimitOutcome::Fresh);
        // Its agent there but unread: an unknown wait.
        assert_eq!(limit_outcome(&mut live.limit, &check, Some(true), t1), LimitOutcome::ParkUnread);
        assert_eq!(limit_outcome(&mut live.limit, &check, None, t1), LimitOutcome::ParkUnread);
        // The fresh attempt, as Retry makes it.
        let attempts = live.run.attempts.len();
        let (before, step) = limit_fresh(&mut live, "3");
        assert_eq!(before, attempts);
        assert!(matches!(step, Step::Start { .. }));
        assert_eq!(live.run.attempts.len(), attempts + 1);
        assert!(matches!(live.run.state, RunState::Running { .. }));
        assert_eq!(live.limit.due_since, None);
    }

    #[test]
    fn a_continue_runs_the_stage_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut live = leased(dir.path(), "t1", limited_on("codex", "2026-11-29T06:00:00Z"));
        live.limit = LimitWait {
            due_since: Some(Instant::now()),
            now: true,
            busy: false,
            picked: Some((2, Instant::now())),
            failed_sends: 1,
        };
        live.idle_since = Some(Instant::now());
        assert!(limit_continued(&mut live));
        assert!(matches!(live.run.state, RunState::Running { ref stage } if stage == "triage"));
        assert!(live.run.limit_continued_at.is_some());
        assert_eq!(
            (live.limit.due_since, live.limit.now, live.limit.picked, live.limit.failed_sends),
            (None, false, None, 0)
        );
        assert_eq!(live.idle_since, None);
        // Only a limited run continues.
        assert!(!limit_continued(&mut live));
    }

    #[test]
    fn only_this_instances_listed_runs_hold_an_agent() {
        let limited = || limited_on("codex", "2026-11-29T06:00:00Z");
        let login = |mut live: LiveRun| {
            let stage = run_stage(&live.run);
            live.run.state = RunState::NeedsYou {
                stage,
                question: "Codex isn't signed in on this Mac; sign in in its tab, then Retry".into(),
            };
            live.run.parked_on = Some(::factory::ParkedOn {
                cause: "login".into(),
                agent: "claude-code".into(),
            });
            live
        };
        let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
        let mine = leased(dirs[0].path(), "listed", limited());
        let archived = login(leased(dirs[1].path(), "archived", limited()));
        let gone = leased(dirs[2].path(), "deleted", limited());
        // Another instance drives it: shown here from its run.json only.
        let _theirs_lease = ::factory::lease_run(dirs[3].path(), "run-1").unwrap();
        let mut theirs = leased(dirs[3].path(), "listed", limited());
        assert!(!theirs.held());
        theirs.run.id = "theirs".into();
        let tasks = [
            crate::workspace::factory_board::tests::task("listed", 1, false),
            crate::workspace::factory_board::tests::task("archived", 1, true),
        ];
        let runs = [mine, archived, gone, theirs];
        let holding = holding_runs(runs.iter(), &tasks);
        assert_eq!(holding.len(), 1);
        // Keep-awake follows the same runs: only this instance's run of a
        // listed task keeps the Mac awake.
        assert!(awake_wanted(runs.iter(), &tasks));
        assert!(!awake_wanted(runs[1..].iter(), &tasks));
        assert_eq!(holding[0].task_id, "listed");
        assert_eq!(
            super::super::factory_queue::held_agents(&holding),
            std::collections::HashSet::from(["codex".to_string()])
        );
        // The archived task's login park holds nothing.
        assert!(holding.iter().all(|r| r.parked_on.is_none()));
    }

    #[test]
    fn a_run_cut_short_on_load_is_reported_as_parked() {
        let dir = tempfile::tempdir().unwrap();
        let lease = ::factory::lease_run(dir.path(), "run-1").unwrap();
        // Running with no tab yet: openOrchestra quit before it opened.
        let (live, parked) = adopt_run(dir.path(), "t".into(), m1_run(), PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2");
        assert!(parked);
        assert!(live.run.is_stalled());
        // One with its tab is not parked.
        let dir = tempfile::tempdir().unwrap();
        let lease = ::factory::lease_run(dir.path(), "run-1").unwrap();
        let mut run = m1_run();
        run.current_mut().unwrap().tab_id = Some(3);
        let (live, parked) = adopt_run(dir.path(), "t".into(), run, PathBuf::from("/wt"), "w1", lease, &Blueprint::builtin(), "2");
        assert!(!parked);
        assert!(matches!(live.run.state, RunState::Running { .. }));
    }

    #[test]
    fn the_factory_runs_the_agents_it_can_give_a_turn() {
        assert!(factory_supported(&AgentKind::ClaudeCode));
        assert!(factory_supported(&AgentKind::Codex));
        assert!(factory_supported(&AgentKind::Pi));
        assert!(factory_supported(&AgentKind::Antigravity));
        assert!(!factory_supported(&AgentKind::OpenCode));
        assert!(!factory_supported(&AgentKind::Kimi));
        assert!(!factory_supported(&AgentKind::Muse));
        assert!(!factory_supported(&AgentKind::Grok));
        assert!(!factory_supported(&AgentKind::Other("aider".into())));
    }

    #[test]
    fn an_unsupported_task_agent_is_told_to_pick_another() {
        assert_eq!(
            unsupported_task_agent_note(&agent_display(&AgentKind::Grok)),
            format!(
                "The factory cannot run {} yet. Pick another agent for this task.",
                agent_display(&AgentKind::Grok)
            )
        );
    }

    // The predicate and the launch rule never drift apart: a supported
    // kind always has a stage opener, and only those have one.
    #[test]
    fn factory_supported_is_having_a_stage_opener() {
        for kind in [
            AgentKind::ClaudeCode,
            AgentKind::Codex,
            AgentKind::Pi,
            AgentKind::OpenCode,
            AgentKind::Kimi,
            AgentKind::Grok,
            AgentKind::Muse,
            AgentKind::Antigravity,
            AgentKind::Other("aider".into()),
        ] {
            assert_eq!(
                factory_supported(&kind),
                agent_runtime::stage_opener(&kind, "x").is_some(),
                "{kind}"
            );
        }
    }

    // A run that picked Antigravity to review keeps that choice in its
    // saved workflow, which every load parses again.
    #[test]
    fn a_run_reviewed_by_antigravity_reloads_its_workflow() {
        let dir = tempfile::tempdir().unwrap();
        let ready = ready_pr();
        for (task_kind, review) in [
            (AgentKind::ClaudeCode, "antigravity"),
            (AgentKind::Antigravity, "same"),
        ] {
            let bp = with_review_agent(&ready, &task_kind, Some(review));
            assert!(bp.stages.values().any(|s| s.agent.as_deref() == Some("antigravity")));
            ::factory::save_blueprint_snapshot(dir.path(), "run-1", &bp).unwrap();
            let loaded = ::factory::load_blueprint_snapshot(dir.path(), "run-1").unwrap();
            assert_eq!(loaded, Some(bp.clone()));
            let review_stage = bp.stages.values().find(|s| s.agent.as_deref() == Some("antigravity")).unwrap();
            assert_eq!(stage_agent(review_stage, &task_kind), AgentKind::Antigravity);
        }
    }

    #[test]
    fn factory_is_offered_for_one_project_and_a_plain_supported_agent() {
        let claude = AgentKind::ClaudeCode;
        assert!(factory_offered(1, Some(&claude), false));
        assert!(!factory_offered(2, Some(&claude), false));
        assert!(!factory_offered(1, Some(&claude), true));
        assert!(!factory_offered(1, Some(&AgentKind::OpenCode), false));
        assert!(!factory_offered(1, None, false));
    }

    #[test]
    fn a_factory_run_picks_one_project_and_a_plain_task_ticks_several() {
        let v = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        // A factory run: a click swaps the project, and the one picked stays.
        assert_eq!(repos_after_click(&v(&["a"]), "b", true), v(&["b"]));
        assert_eq!(repos_after_click(&v(&["a"]), "a", true), v(&["a"]));
        // A plain task: ticks add and remove, but the last one stays.
        assert_eq!(repos_after_click(&v(&["a"]), "b", false), v(&["a", "b"]));
        assert_eq!(repos_after_click(&v(&["a", "b"]), "a", false), v(&["b"]));
        assert_eq!(repos_after_click(&v(&["a"]), "a", false), v(&["a"]));
        assert_eq!(repos_after_click(&[], "a", false), v(&["a"]));
    }

    #[test]
    fn bar_offers_answer_for_an_ask() {
        let (mut run, _) = ::factory::Run::start(
            "r1",
            "t1",
            "Add CSV export",
            &Blueprint::builtin(),
            BTreeMap::new(),
            "1",
        );
        run.state = RunState::NeedsYou {
            stage: "triage".into(),
            question: "Which CSV dialect?".into(),
        };
        // No result on the attempt: a stall, which Retry restarts.
        assert!(run.is_stalled());
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, true).unwrap().1, FactoryBarAction::Retry);
        run.current_mut().unwrap().result = Some(::factory::StageResult::Ask {
            question: "Which CSV dialect?".into(),
        });
        assert!(run.is_asking());
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, true).unwrap().1, FactoryBarAction::Answer);
        // Driven by another instance: still no button.
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, false).unwrap().1, FactoryBarAction::None);
    }

    #[test]
    fn bar_text_for_each_state() {
        let bp = ::factory::Blueprint::builtin();
        let (mut run, _) = ::factory::Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        let mut bar = |state: RunState| {
            run.state = state;
            factory_bar_text(Some(&Blueprint::builtin()), &run, true)
        };
        assert_eq!(
            bar(RunState::Running {
                stage: "triage".into()
            }),
            Some(("Factory: triage running".to_string(), FactoryBarAction::None))
        );
        assert_eq!(
            bar(RunState::AwaitingApproval {
                stage: "implement".into()
            }),
            Some((
                "Factory: implement is ready for approval".to_string(),
                FactoryBarAction::Approve
            ))
        );
        assert_eq!(
            bar(RunState::NeedsYou {
                stage: "triage".into(),
                question: "Which CSV dialect?".into()
            }),
            Some((
                "Factory: triage needs you: Which CSV dialect?".to_string(),
                FactoryBarAction::Retry
            ))
        );
        assert_eq!(
            bar(RunState::Failed {
                stage: "handoff".into(),
                reason: "the repository has no remote to push to".into()
            }),
            Some((
                "Factory: handoff failed: the repository has no remote to push to".to_string(),
                FactoryBarAction::Retry
            ))
        );
        assert_eq!(bar(RunState::Completed), None);
        // Free text stays on the bar's one line.
        assert_eq!(
            bar(RunState::NeedsYou {
                stage: "triage".into(),
                question: "Which one?\nA or B".into()
            })
            .map(|(text, _)| text),
            Some("Factory: triage needs you: Which one? A or B".to_string())
        );
        // Queued: waiting for a slot, nothing to press.
        assert_eq!(
            bar(RunState::Queued { since: "1".into() }),
            Some(("Factory: triage queued".to_string(), FactoryBarAction::None))
        );
        // Driven by another instance: shown, with no button.
        run.state = RunState::Failed {
            stage: "triage".into(),
            reason: "no".into(),
        };
        assert_eq!(
            factory_bar_text(Some(&Blueprint::builtin()), &run, false),
            Some((
                "Factory: triage failed: no (another openOrchestra instance is running it)"
                    .to_string(),
                FactoryBarAction::None
            ))
        );
        run.state = RunState::Completed;
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, false), None);
    }

    #[test]
    fn bar_offers_review_for_a_stage_waiting_with_open_questions() {
        let bp = ::factory::Blueprint::builtin();
        let (mut run, _) = ::factory::Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        // spec declares `open_questions`; triage does not.
        run.attempts[0].stage = "spec".into();
        run.state = RunState::AwaitingApproval {
            stage: "spec".into(),
        };
        let with = |questions: &str| ::factory::StageResult::Done {
            next: Some("implement".into()),
            outputs: BTreeMap::from([(
                "open_questions".to_string(),
                serde_json::json!(questions),
            )]),
        };
        run.current_mut().unwrap().result = Some(with(r#"[{"question":"Which?"}]"#));
        assert_eq!(
            factory_bar_text(Some(&Blueprint::builtin()), &run, true),
            Some((
                "Factory: spec is ready for approval".to_string(),
                FactoryBarAction::Review
            ))
        );
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, false).unwrap().1, FactoryBarAction::None);
        run.current_mut().unwrap().result = Some(with("[]"));
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, true).unwrap().1, FactoryBarAction::Approve);
        // The same list from a stage that does not declare it: no cards to
        // review, so Approve.
        run.current_mut().unwrap().result = Some(with(r#"[{"question":"Which?"}]"#));
        run.attempts[0].stage = "triage".into();
        run.state = RunState::AwaitingApproval {
            stage: "triage".into(),
        };
        assert_eq!(factory_bar_text(Some(&Blueprint::builtin()), &run, true).unwrap().1, FactoryBarAction::Approve);
    }

    #[test]
    fn run_ids_are_stamp_digits() {
        assert_eq!(new_run_id("2026-11-26T10:15:00Z"), "run-20261126T101500");
        // `now_stamp()` is epoch seconds today.
        assert_eq!(new_run_id("1764152100"), "run-1764152100");
    }

    #[test]
    fn stall_waits_then_nudges_once_then_parks() {
        assert!(matches!(
            stall_action(Duration::from_secs(10), 0),
            StallAction::Wait
        ));
        assert!(matches!(
            stall_action(Duration::from_secs(45), 0),
            StallAction::Nudge
        ));
        assert!(matches!(
            stall_action(Duration::from_secs(45), 1),
            StallAction::Park
        ));
        assert!(matches!(
            stall_action(Duration::from_secs(44), 1),
            StallAction::Wait
        ));
    }

    #[test]
    fn a_stage_agent_that_never_reports_is_stalled_after_90_seconds() {
        assert!(!startup_action(Duration::from_secs(89), false));
        assert!(!startup_action(Duration::from_secs(90), true));
        assert!(startup_action(Duration::from_secs(90), false));
    }

    /// A live tab, with its agent reported and busy, and its screen read.
    fn busy() -> TickView {
        TickView {
            tab_open: true,
            reported: true,
            reported_before: true,
            still_for: Some(Duration::ZERO),
            ..TickView::default()
        }
    }

    #[test]
    fn an_idle_agent_whose_screen_was_not_read_is_not_nudged() {
        let unread = |secs| TickView {
            idle_for: Some(Duration::from_secs(secs)),
            still_for: None,
            ..busy()
        };
        // It may show a login or a prompt the nudge would type into.
        assert_eq!(tick_decision(&unread(45)), TickDecision::Wait);
        // Unread that long, it parks rather than waiting all night.
        assert_eq!(tick_decision(&unread(45 + 599)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&unread(45 + 600)),
            TickDecision::Park(StallCause::NoResult)
        );
        // Read, it is nudged.
        let read = TickView {
            still_for: Some(Duration::ZERO),
            ..unread(45)
        };
        assert_eq!(tick_decision(&read), TickDecision::Nudge);
        // The user's Nudge, likewise.
        assert!(nudge_ready(Some(AgentState::Idle), true));
        assert!(!nudge_ready(Some(AgentState::Idle), false));
    }

    #[test]
    fn tick_reads_a_result_before_anything_else() {
        let v = TickView {
            probed: true,
            tab_open: false,
            reported_before: true,
            launched_for: Some(Duration::from_secs(600)),
            idle_for: Some(Duration::from_secs(600)),
            nudges: 1,
            ..TickView::default()
        };
        assert_eq!(tick_decision(&v), TickDecision::Apply);
        // A result still being written holds off every park.
        let v = TickView {
            probed: false,
            result_pending: true,
            ..v
        };
        assert_eq!(tick_decision(&v), TickDecision::Wait);
    }

    #[test]
    fn tick_parks_a_closed_tab_then_an_exited_agent() {
        let closed = TickView {
            tab_open: false,
            reported: false,
            ..busy()
        };
        assert_eq!(
            tick_decision(&closed),
            TickDecision::Park(StallCause::TabClosed)
        );
        // The record was there and is gone: the agent exited mid-turn.
        let gone = TickView {
            reported: false,
            ..busy()
        };
        assert_eq!(tick_decision(&gone), TickDecision::Park(StallCause::Exited));
        assert_eq!(tick_decision(&busy()), TickDecision::Wait);
    }

    #[test]
    fn tick_watchdog_says_not_started_or_after_a_reload_exited() {
        let fresh = |secs, reloaded| TickView {
            tab_open: true,
            launched_for: Some(Duration::from_secs(secs)),
            reloaded,
            ..TickView::default()
        };
        assert_eq!(tick_decision(&fresh(89, false)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&fresh(90, false)),
            TickDecision::Park(StallCause::NotStarted)
        );
        assert_eq!(tick_decision(&fresh(29, true)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&fresh(30, true)),
            TickDecision::Park(StallCause::Exited)
        );
        // A reloaded run whose agent shows up is not parked.
        let back = TickView {
            reported: true,
            ..fresh(600, true)
        };
        assert_eq!(tick_decision(&back), TickDecision::Wait);
    }

    #[test]
    fn tick_waits_then_nudges_once_then_parks_an_idle_agent() {
        let idle = |secs, nudges| TickView {
            idle_for: Some(Duration::from_secs(secs)),
            nudges,
            ..busy()
        };
        assert_eq!(tick_decision(&idle(44, 0)), TickDecision::Wait);
        assert_eq!(tick_decision(&idle(45, 0)), TickDecision::Nudge);
        assert_eq!(
            tick_decision(&idle(45, 1)),
            TickDecision::Park(StallCause::NoResult)
        );
    }

    #[test]
    fn tick_parks_before_it_nudges() {
        // Idle can show with no record of the tab's own (a legacy record),
        // so every park arm must win over a due nudge.
        let due = TickView {
            idle_for: Some(Duration::from_secs(45)),
            nudges: 0,
            ..busy()
        };
        let closed = TickView {
            tab_open: false,
            reported: false,
            launched_for: Some(Duration::from_secs(90)),
            ..due
        };
        assert_eq!(
            tick_decision(&closed),
            TickDecision::Park(StallCause::TabClosed)
        );
        let gone = TickView {
            reported: false,
            ..due
        };
        assert_eq!(tick_decision(&gone), TickDecision::Park(StallCause::Exited));
        let never = TickView {
            reported: false,
            reported_before: false,
            launched_for: Some(Duration::from_secs(90)),
            ..due
        };
        assert_eq!(
            tick_decision(&never),
            TickDecision::Park(StallCause::NotStarted)
        );
        assert_eq!(tick_decision(&due), TickDecision::Nudge);
    }

    #[test]
    fn tick_never_nudges_or_parks_a_paused_run() {
        let paused = |nudges| TickView {
            idle_for: Some(Duration::from_secs(600)),
            nudges,
            paused: true,
            tab_open: true,
            reported: true,
            reported_before: true,
            ..TickView::default()
        };
        assert_eq!(tick_decision(&paused(0)), TickDecision::Wait);
        assert_eq!(tick_decision(&paused(1)), TickDecision::Wait);
    }

    #[test]
    fn a_paused_run_still_parks_when_its_tab_closes() {
        let closed = TickView {
            paused: true,
            tab_open: false,
            ..TickView::default()
        };
        assert_eq!(
            tick_decision(&closed),
            TickDecision::Park(StallCause::TabClosed)
        );
    }

    /// A live tab whose agent reports `state`, and whose screen the table
    /// read as `screen`.
    fn signalled(state: AgentState, screen: Option<StopKind>) -> TickView {
        TickView {
            signal: Some(state),
            screen,
            ..busy()
        }
    }

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn a_working_agent_is_never_parked_by_its_screen() {
        // A limit or login text quoted in a working agent's own output.
        for screen in [
            StopKind::Login,
            StopKind::Limit,
            StopKind::Permission,
            StopKind::Trust,
        ] {
            let working = TickView {
                quiet_for: Some(9 * MIN),
                ..signalled(AgentState::Running, Some(screen))
            };
            assert_eq!(tick_decision(&working), TickDecision::Wait, "{screen:?}");
            // A screen that cannot be read is never quiet.
            let unread = TickView {
                quiet_for: None,
                ..working
            };
            assert_eq!(tick_decision(&unread), TickDecision::Wait, "{screen:?}");
        }
        // Nor after a long busy stretch with no screen text at all.
        let busy_long = TickView {
            quiet_for: Some(9 * MIN),
            ..signalled(AgentState::Running, None)
        };
        assert_eq!(tick_decision(&busy_long), TickDecision::Wait);
    }

    #[test]
    fn a_quiet_running_agent_is_read_after_ten_minutes() {
        let quiet = |screen| TickView {
            quiet_for: Some(10 * MIN),
            ..signalled(AgentState::Running, screen)
        };
        // Codex keeps "running" at its approval prompt.
        assert_eq!(
            tick_decision(&quiet(Some(StopKind::Permission))),
            TickDecision::Stopped(StopKind::Permission)
        );
        assert_eq!(
            tick_decision(&quiet(Some(StopKind::Limit))),
            TickDecision::Stopped(StopKind::Limit)
        );
        assert_eq!(
            tick_decision(&quiet(Some(StopKind::Login))),
            TickDecision::Stopped(StopKind::Login)
        );
        // Nothing recognised: it waits on something unknown.
        assert_eq!(
            tick_decision(&quiet(None)),
            TickDecision::Stopped(StopKind::Unknown)
        );
    }

    #[test]
    fn a_waiting_agent_is_never_nudged() {
        for mins in [0, 1, 5, 9] {
            let waiting = TickView {
                waiting_for: Some(mins * MIN),
                // Even with an idle clock running (a stale one).
                idle_for: Some(mins * MIN + Duration::from_secs(45)),
                ..signalled(AgentState::Waiting, None)
            };
            assert_eq!(tick_decision(&waiting), TickDecision::Wait, "{mins} min");
        }
        // An idle agent on a login screen is not typed into either.
        let idle_login = TickView {
            idle_for: Some(Duration::from_secs(45)),
            ..signalled(AgentState::Idle, Some(StopKind::Login))
        };
        assert_eq!(
            tick_decision(&idle_login),
            TickDecision::Stopped(StopKind::Login)
        );
        // A waiting agent's recognised prompt parks once its screen settles.
        let asking = TickView {
            waiting_for: Some(Duration::from_secs(3)),
            still_for: Some(Duration::from_secs(3)),
            ..signalled(AgentState::Waiting, Some(StopKind::Permission))
        };
        assert_eq!(
            tick_decision(&asking),
            TickDecision::Stopped(StopKind::Permission)
        );
        // An idle agent showing nothing known keeps today's nudge.
        let idle = TickView {
            idle_for: Some(Duration::from_secs(45)),
            ..signalled(AgentState::Idle, None)
        };
        assert_eq!(tick_decision(&idle), TickDecision::Nudge);
    }

    #[test]
    fn a_waiting_agent_running_an_allowed_command_is_not_parked() {
        // Claude Code says "waiting" until its next tool, through the whole
        // command it was allowed to run: its output keeps the screen moving.
        let moving = |still, screen| TickView {
            waiting_for: Some(still),
            still_for: Some(still),
            ..signalled(AgentState::Waiting, screen)
        };
        let s = Duration::from_secs;
        assert_eq!(
            tick_decision(&moving(s(2), Some(StopKind::Login))),
            TickDecision::Wait
        );
        assert_eq!(tick_decision(&moving(s(2), None)), TickDecision::Wait);
        // A screen that cannot be read never settles: no cause is taken.
        let unread = TickView {
            waiting_for: Some(s(30)),
            still_for: None,
            ..signalled(AgentState::Waiting, Some(StopKind::Login))
        };
        assert_eq!(tick_decision(&unread), TickDecision::Wait);
        // Once distinct reads show it holding still, it is the prompt.
        assert_eq!(
            tick_decision(&moving(s(3), Some(StopKind::Login))),
            TickDecision::Stopped(StopKind::Login)
        );
    }

    #[test]
    fn an_unreadable_waiting_or_quiet_screen_parks_after_ten_minutes() {
        // Scrolled back, copy mode, no view: nothing is typed, and after ten
        // minutes the run parks as waiting on something unknown.
        let waiting = |for_| TickView {
            waiting_for: Some(for_),
            still_for: None,
            ..signalled(AgentState::Waiting, None)
        };
        assert_eq!(tick_decision(&waiting(9 * MIN)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&waiting(10 * MIN)),
            TickDecision::Stopped(StopKind::Unknown)
        );
        let quiet = TickView {
            quiet_for: Some(10 * MIN),
            ..signalled(AgentState::Running, None)
        };
        assert_eq!(tick_decision(&quiet), TickDecision::Stopped(StopKind::Unknown));
        // A state this build does not know is treated as running.
        let unknown = |q| TickView {
            quiet_for: Some(q),
            ..signalled(AgentState::Unknown, Some(StopKind::Login))
        };
        assert_eq!(tick_decision(&unknown(9 * MIN)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&unknown(10 * MIN)),
            TickDecision::Stopped(StopKind::Login)
        );
    }

    #[test]
    fn an_unknown_waiting_screen_parks_after_ten_minutes() {
        let waiting = |for_, screen| TickView {
            waiting_for: Some(for_),
            ..signalled(AgentState::Waiting, screen)
        };
        let almost = 10 * MIN - Duration::from_secs(1);
        assert_eq!(tick_decision(&waiting(almost, None)), TickDecision::Wait);
        assert_eq!(
            tick_decision(&waiting(10 * MIN, None)),
            TickDecision::Stopped(StopKind::Unknown)
        );
        assert_eq!(
            tick_decision(&waiting(almost, Some(StopKind::Unknown))),
            TickDecision::Wait
        );
        assert_eq!(
            tick_decision(&waiting(10 * MIN, Some(StopKind::Unknown))),
            TickDecision::Stopped(StopKind::Unknown)
        );
        // A paused agent's wait is the user's.
        let paused = TickView {
            paused: true,
            ..waiting(30 * MIN, Some(StopKind::Login))
        };
        assert_eq!(tick_decision(&paused), TickDecision::Wait);
    }

    #[test]
    fn a_login_screen_on_reload_is_not_exited() {
        let reloaded = |secs, screen| TickView {
            tab_open: true,
            launched_for: Some(Duration::from_secs(secs)),
            reloaded: true,
            screen,
            ..TickView::default()
        };
        assert_eq!(
            tick_decision(&reloaded(30, Some(StopKind::Login))),
            TickDecision::Stopped(StopKind::Login)
        );
        assert_eq!(
            tick_decision(&reloaded(30, Some(StopKind::Trust))),
            TickDecision::Stopped(StopKind::Trust)
        );
        // Its record may still be on the way: the screen waits a little.
        assert_eq!(
            tick_decision(&reloaded(5, Some(StopKind::Login))),
            TickDecision::Wait
        );
        // Nothing on screen: exited, as before.
        assert_eq!(
            tick_decision(&reloaded(30, None)),
            TickDecision::Park(StallCause::Exited)
        );
        // A fresh tab on a trust prompt parks with that, not "not started".
        let fresh = TickView {
            reloaded: false,
            ..reloaded(90, Some(StopKind::Trust))
        };
        assert_eq!(tick_decision(&fresh), TickDecision::Stopped(StopKind::Trust));
    }

    #[test]
    fn an_idle_agent_with_only_stale_lines_gets_the_nudge() {
        // Signed in and resumed: its old error line is still on screen.
        let kind = AgentKind::ClaudeCode;
        let stale = "  ⎿  Login expired · Please run /login\n● Carrying on\n\n> ";
        let baseline = super::super::factory_screen::screen_counts(&kind, stale);
        let later = format!("{stale}\n● Done editing, no result written\n\n> ");
        let cause = screen_cause_since(&kind, &later, chrono::Utc::now(), Some(&baseline));
        assert_eq!(cause, None);
        let idle = TickView {
            idle_for: Some(Duration::from_secs(45)),
            ..signalled(AgentState::Idle, cause.as_ref().map(StopCause::kind))
        };
        assert_eq!(tick_decision(&idle), TickDecision::Nudge);
    }

    #[test]
    fn a_nudge_types_only_into_an_idle_agent() {
        assert!(nudge_ready(Some(AgentState::Idle), true));
        for state in [
            Some(AgentState::Waiting),
            Some(AgentState::Running),
            Some(AgentState::Unknown),
            None,
        ] {
            assert!(!nudge_ready(state, true), "{state:?}");
        }
    }

    #[test]
    fn a_stopped_run_raises_no_failure_alert() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        assert_eq!(run.stop(&bp, "2"), Step::Fail);
        assert!(!failure_alert(&run), "the user stopped it");
        let (mut run, _) = Run::start("r2", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        run.foreman_failed("the task's worktree is gone", "2");
        assert!(failure_alert(&run), "a real failure still alerts");
    }

    #[test]
    fn an_undelivered_nudge_is_taken_back() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        assert!(run.nudge());
        take_back_nudge(&mut run);
        assert_eq!(run.current().unwrap().nudges, 0, "it never reached the agent");
        // Never below none.
        take_back_nudge(&mut run);
        assert_eq!(run.current().unwrap().nudges, 0);
        // An earlier, delivered nudge stays counted.
        assert!(run.nudge());
        assert!(run.nudge());
        take_back_nudge(&mut run);
        assert_eq!(run.current().unwrap().nudges, 1);
    }

    #[test]
    fn a_nudge_to_a_gone_agent_says_so() {
        assert_eq!(
            nudge_gone_note("ui-polish", "spec", Some(false)),
            "‘ui-polish’: the spec agent isn't running, so the nudge was not sent. Use Retry stage."
        );
        assert_eq!(
            nudge_gone_note("ui-polish", "spec", None),
            "‘ui-polish’: openOrchestra could not tell whether the spec agent is running, so the nudge was not sent."
        );
    }

    #[test]
    fn a_handoff_after_stop_says_the_pr_was_already_open() {
        let url = "https://github.com/o/r/pull/7";
        assert_eq!(
            handoff_note("ui-polish", url, false),
            "‘ui-polish’: draft PR opened: https://github.com/o/r/pull/7"
        );
        assert_eq!(
            handoff_note("ui-polish", url, true),
            "‘ui-polish’: stopped, but its draft PR had already been opened: https://github.com/o/r/pull/7"
        );
    }

    #[test]
    fn only_a_watched_agent_has_an_activity() {
        let quiet = Duration::from_secs(12);
        // Another instance drives the run: nothing seen here.
        assert_eq!(agent_watch(false, true, true, Some(quiet)), None);
        // No agent tab (a foreman stage, or before the tab opens).
        assert_eq!(agent_watch(true, false, false, None), None);
        // The tab opened and its agent has not reported yet.
        assert_eq!(agent_watch(true, true, false, None), Some(AgentWatch::Starting));
        assert_eq!(agent_watch(true, true, true, None), Some(AgentWatch::Working));
        assert_eq!(agent_watch(true, true, true, Some(quiet)), Some(AgentWatch::Quiet(quiet)));
    }

    #[test]
    fn pause_waits_for_the_agent_and_for_an_answer_being_typed() {
        // Escape at a folder-trust prompt exits Claude Code.
        assert!(!pause_ready(false, None));
        assert!(pause_ready(true, None));
        // Escape mid-answer can wipe the answer's line.
        assert!(!pause_ready(true, Some("use the v2 API")));
    }

    #[test]
    fn a_paused_run_still_parks_when_its_agent_exits() {
        let exited = TickView {
            paused: true,
            tab_open: true,
            reported_before: true,
            reported: false,
            ..TickView::default()
        };
        assert_eq!(
            tick_decision(&exited),
            TickDecision::Park(StallCause::Exited)
        );
    }

    #[test]
    fn resume_line_names_only_app_paths() {
        let line = resume_line(
            Path::new("/w/.harness/factory/r/triage-1/result.json"),
            Path::new("/w/.harness/factory/r/triage-1/prompt.md"),
        );
        assert_eq!(
            line,
            "Carry on with this openOrchestra factory stage. When it is done, write your result to /w/.harness/factory/r/triage-1/result.json as described in /w/.harness/factory/r/triage-1/prompt.md."
        );
    }

    #[test]
    fn nudge_line_is_unchanged() {
        let line = nudge_line(
            Path::new("/w/.harness/factory/r/triage-1/result.json"),
            Path::new("/w/.harness/factory/r/triage-1/prompt.md"),
        );
        assert_eq!(
            line,
            "You have not written your openOrchestra factory result yet. When this stage is done, write it to /w/.harness/factory/r/triage-1/result.json as described in /w/.harness/factory/r/triage-1/prompt.md."
        );
    }

    #[test]
    fn an_empty_result_file_is_no_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result.json");
        assert!(!has_content(&path));
        std::fs::write(&path, "").unwrap();
        assert!(!has_content(&path), "a 0-byte file must not hold off a park");
        std::fs::write(&path, "{").unwrap();
        assert!(has_content(&path));
    }

    fn named_yaml(name: &str) -> String {
        format!(
            "blueprint:\n  name: {name}\n  start:\n    to: build\n  stages:\n    build:\n      worker: builder\n      prompt: Build it.\n      to: end\n"
        )
    }

    fn names(workflows: &[Blueprint]) -> Vec<&str> {
        workflows.iter().map(|b| b.name.as_str()).collect()
    }

    /// What New Task and the start check see, and the warnings shown at
    /// startup: today's pair, through the sources.
    fn loaded(data_dir: &Path) -> (Vec<Blueprint>, Vec<String>) {
        let sources = load_workflows(data_dir);
        (loaded_workflows(&sources), workflow_warnings(&sources))
    }

    fn write_workflow(data_dir: &Path, folder: &str, yaml: &str) -> PathBuf {
        let dir = data_dir.join("factory").join("workflows").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blueprint.yaml"), yaml).unwrap();
        dir
    }

    fn labels(sources: &[WorkflowSource]) -> Vec<&str> {
        sources.iter().map(|s| s.label.as_str()).collect()
    }

    #[test]
    fn sources_list_builtins_then_yours_and_broken_ones_with_their_folder() {
        let data = tempfile::tempdir().unwrap();
        let mine = write_workflow(data.path(), "mine", &named_yaml("Mine"));
        let broken = write_workflow(data.path(), "broken", "blueprint: [not, a, map");
        let factory_dir = data.path().join("factory");
        std::fs::write(factory_dir.join("blueprint.yaml"), "blueprint: [not").unwrap();
        let sources = load_workflows(data.path());
        assert_eq!(
            labels(&sources),
            [
                "Request to PR",
                "Request to Ready PR",
                "broken",
                "Mine",
                "blueprint.yaml"
            ]
        );
        assert!(matches!(sources[0].origin, Origin::Builtin));
        assert!(matches!(sources[1].origin, Origin::Builtin));
        assert!(matches!(&sources[2].origin, Origin::Folder(dir) if *dir == broken));
        assert!(sources[2].workflow.is_err());
        assert!(matches!(&sources[3].origin, Origin::Folder(dir) if *dir == mine));
        assert_eq!(sources[3].workflow.as_ref().unwrap().name, "Mine");
        assert!(matches!(&sources[4].origin, Origin::Legacy(dir) if *dir == factory_dir));
        assert!(sources[4].workflow.is_err());
        assert!(sources.iter().all(|s| !s.replaces_builtin));
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_huge_workflow_is_listed_as_unreadable_without_blocking() {
        use std::os::unix::ffi::OsStrExt as _;
        let data = tempfile::tempdir().unwrap();
        let fifo_dir = data.path().join("factory").join("workflows").join("fifo");
        std::fs::create_dir_all(&fifo_dir).unwrap();
        let c = std::ffi::CString::new(fifo_dir.join("blueprint.yaml").as_os_str().as_bytes())
            .unwrap();
        // SAFETY: `c` is a valid NUL-terminated path for the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        write_workflow(data.path(), "huge", &format!("{}#{}\n", named_yaml("Huge"), "x".repeat(256 * 1024)));
        let path = data.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load_workflows(&path));
        });
        let sources = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("loading the workflows blocked on a FIFO");
        let err = |label: &str| {
            sources
                .iter()
                .find(|s| s.label == label)
                .unwrap_or_else(|| panic!("{label} is listed"))
                .workflow
                .clone()
                .unwrap_err()
        };
        assert!(err("fifo").contains("not a regular file"), "{}", err("fifo"));
        assert!(err("huge").contains("over 256 KB"), "{}", err("huge"));
    }

    #[test]
    fn a_user_workflow_named_like_a_builtin_replaces_it_and_says_so() {
        let data = tempfile::tempdir().unwrap();
        let mine = write_workflow(data.path(), "my-pr", &named_yaml("Request to PR"));
        let sources = load_workflows(data.path());
        assert_eq!(
            labels(&sources),
            ["Request to Ready PR", "Request to PR"],
            "the built-in Request to PR is not listed beside yours"
        );
        assert!(matches!(&sources[1].origin, Origin::Folder(dir) if *dir == mine));
        assert!(sources[1].replaces_builtin);
        assert!(!sources[0].replaces_builtin);
        assert!(
            sources[1]
                .workflow
                .as_ref()
                .unwrap()
                .stage("build")
                .is_some()
        );
    }

    #[test]
    fn new_task_still_sees_only_loaded_workflows() {
        let data = tempfile::tempdir().unwrap();
        write_workflow(data.path(), "a", &named_yaml("Mine"));
        write_workflow(data.path(), "a-b", &named_yaml("Other"));
        write_workflow(data.path(), "b", &named_yaml("Mine"));
        write_workflow(data.path(), "broken", "blueprint: [not, a, map");
        write_workflow(data.path(), "my-pr", &named_yaml("Request to PR"));
        let factory_dir = data.path().join("factory");
        std::fs::write(factory_dir.join("blueprint.yaml"), named_yaml("Legacy")).unwrap();
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(
            names(&workflows),
            [
                "Request to PR",
                "Request to Ready PR",
                "Mine",
                "Other",
                "Legacy"
            ],
            "folders sort by path, as before"
        );
        assert!(workflows[0].stage("build").is_some());
        let root = factory_dir.join("workflows");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert_eq!(
            warnings[0],
            format!(
                "Factory workflow {} has the same name as another one; it replaces it.",
                root.join("b").join("blueprint.yaml").display()
            )
        );
        assert!(warnings[1].starts_with(&format!(
            "Factory workflow {} did not load (",
            root.join("broken").join("blueprint.yaml").display()
        )));
        // The sources keep both same-name files for the editor to show.
        let sources = load_workflows(data.path());
        assert_eq!(
            labels(&sources),
            [
                "Request to Ready PR",
                "Mine",
                "Other",
                "Mine",
                "broken",
                "Request to PR",
                "Legacy"
            ]
        );
    }

    #[test]
    fn the_builtins_are_listed_when_the_user_has_no_workflows() {
        let data = tempfile::tempdir().unwrap();
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(workflows, Blueprint::builtins());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn user_workflows_join_the_builtins_and_replace_by_name() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("factory").join("workflows");
        for (folder, yaml) in [
            ("mine", named_yaml("Mine")),
            ("my-pr", named_yaml("Request to PR")),
            ("broken", "blueprint: [not, a, map".to_string()),
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("blueprint.yaml"), yaml).unwrap();
        }
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(
            names(&workflows),
            ["Request to PR", "Request to Ready PR", "Mine"]
        );
        assert!(
            workflows[0].stage("build").is_some(),
            "the user's Request to PR replaces the built-in in its place"
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let broken = root.join("broken").join("blueprint.yaml");
        assert!(
            warnings[0].starts_with(&format!(
                "Factory workflow {} did not load (",
                broken.display()
            )),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].ends_with("); it is left out."),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn a_second_user_workflow_of_the_same_name_replaces_the_first_with_a_warning() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("factory").join("workflows");
        for folder in ["a", "b"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("blueprint.yaml"), named_yaml("Mine")).unwrap();
        }
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(
            names(&workflows),
            ["Request to PR", "Request to Ready PR", "Mine"]
        );
        let later = root.join("b").join("blueprint.yaml");
        assert_eq!(
            warnings,
            [format!(
                "Factory workflow {} has the same name as another one; it replaces it.",
                later.display()
            )]
        );
    }

    #[test]
    fn the_old_single_blueprint_file_is_listed_too() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("factory");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blueprint.yaml"), named_yaml("mine")).unwrap();
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(
            names(&workflows),
            ["Request to PR", "Request to Ready PR", "mine"]
        );
        assert!(warnings.is_empty(), "{warnings:?}");

        std::fs::write(dir.join("blueprint.yaml"), "blueprint: [not, a, map").unwrap();
        let (workflows, warnings) = loaded(data.path());
        assert_eq!(workflows, Blueprint::builtins());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let old = dir.join("blueprint.yaml");
        assert!(
            warnings[0].starts_with(&format!(
                "Factory workflow {} did not load (",
                old.display()
            )),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].ends_with("); it is left out."),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn a_run_follows_the_workflow_of_its_name_else_request_to_pr() {
        let workflows = Blueprint::builtins();
        assert_eq!(
            workflow_named(&workflows, "Request to Ready PR").name,
            "Request to Ready PR"
        );
        assert_eq!(workflow_named(&workflows, "default").name, "Request to PR");
        assert_eq!(workflow_named(&workflows, "gone").name, "Request to PR");
    }

    fn agent_stage(agent: Option<&str>) -> ::factory::Stage {
        let mut stage = user_bp().stage("build").unwrap().clone();
        stage.agent = agent.map(str::to_string);
        stage
    }

    #[test]
    fn other_is_codex_unless_the_task_runs_codex() {
        let other = agent_stage(Some("other"));
        assert_eq!(stage_agent(&other, &AgentKind::Pi), AgentKind::Codex);
        assert_eq!(
            stage_agent(&other, &AgentKind::ClaudeCode),
            AgentKind::Codex
        );
        assert_eq!(
            stage_agent(&other, &AgentKind::Codex),
            AgentKind::ClaudeCode
        );
        assert_eq!(
            stage_agent(&agent_stage(None), &AgentKind::Pi),
            AgentKind::Pi
        );
        assert_eq!(
            stage_agent(&agent_stage(None), &AgentKind::Codex),
            AgentKind::Codex
        );
        assert_eq!(
            stage_agent(&agent_stage(Some("pi")), &AgentKind::ClaudeCode),
            AgentKind::Pi
        );
        assert_eq!(
            stage_agent(&agent_stage(Some("claude-code")), &AgentKind::Codex),
            AgentKind::ClaudeCode
        );
    }

    fn ready_pr() -> Blueprint {
        Blueprint::builtin_named("Request to Ready PR").unwrap()
    }

    #[test]
    fn a_stale_approval_retries_once_the_skill_is_approved_again() {
        let review = ::factory::SkillReview {
            source: "kept".into(),
            path: "/s/SKILL.md".into(),
            fingerprint: "b".into(),
        };
        // Changed back to what was approved: nothing to review, so retry.
        assert_eq!(after_stale_approval(Ok(None)), StaleApproval::Retry);
        // Changed to something new: held for that.
        assert_eq!(after_stale_approval(Ok(Some(review.clone()))), StaleApproval::Hold(review));
        // Unreadable: stays as it is.
        assert_eq!(after_stale_approval(Err(std::io::Error::other("x"))), StaleApproval::Stay);
    }

    /// A run on the built-in workflow, at its first stage, with a kept
    /// skill no one approved for repo `repo` in `store`: `(live, key, kept
    /// SKILL.md)`.
    fn run_with_kept_skill(wt: &Path, repo: &Path, store: &Path) -> (LiveRun, String, PathBuf) {
        let live = live_run(wt.to_str().unwrap(), &[3]);
        let key = ::factory::repo_key(repo);
        let kept = store.join(&key).join("verify").join("SKILL.md");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "# Verify\n\nStart the app.\n").unwrap();
        (live, key, kept)
    }

    /// Run `live` moved on to a verify attempt.
    fn at_verify(live: &mut LiveRun) {
        let mut attempt = live.run.attempts[0].clone();
        attempt.stage = "verify".into();
        live.run.attempts.push(attempt);
        live.run.state = RunState::Running { stage: "verify".into() };
    }

    #[test]
    fn early_approval_skips_the_verify_hold() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (mut live, key, kept) = run_with_kept_skill(wt.path(), repo.path(), &store);
        // Asked as the run starts, hours before verify.
        assert!(early_skill_due(&live.blueprint, &live.run));
        let review = early_skill_review(&live.blueprint, &live.run, wt.path(), &store, &key)
            .unwrap()
            .expect("the kept skill to approve up front");
        assert_eq!((review.source.as_str(), review.path.as_path()), ("kept", kept.as_path()));
        // Approving it early records the approval only: the run is not held.
        assert!(::factory::approve_skill(&store, &key, &review).unwrap());
        assert!(!held_for_skill(&live.run));
        // Nothing left to ask, and verify starts without stopping.
        assert_eq!(early_skill_review(&live.blueprint, &live.run, wt.path(), &store, &key).unwrap(), None);
        at_verify(&mut live);
        assert_eq!(prepare_verify_launch(&mut live, "verify", &store, Some(repo.path())), Ok(None));
        assert!(live.run.current().unwrap().inputs.contains_key("skills"), "handed its skills");
    }

    #[test]
    fn edited_after_early_approval_still_holds() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (mut live, key, kept) = run_with_kept_skill(wt.path(), repo.path(), &store);
        let review = early_skill_review(&live.blueprint, &live.run, wt.path(), &store, &key)
            .unwrap()
            .expect("asked up front");
        assert!(::factory::approve_skill(&store, &key, &review).unwrap());
        // Another run's verify adds a gotcha after the early approval.
        std::fs::write(&kept, "# Verify\n\nStart the app.\n\n- Gotcha: wait for the port.\n").unwrap();
        // Asked again, for the skill as it is now.
        let again = early_skill_review(&live.blueprint, &live.run, wt.path(), &store, &key)
            .unwrap()
            .expect("asked again for the changed skill");
        assert_ne!(again.fingerprint, review.fingerprint);
        // Left unapproved, verify still stops and asks, as today.
        at_verify(&mut live);
        let held = prepare_verify_launch(&mut live, "verify", &store, Some(repo.path()))
            .unwrap()
            .expect("held for the changed skill");
        assert_eq!(held, again);
        live.run.hold_for_skill(held);
        assert!(held_for_skill(&live.run));
        // Held: the hold asks, not the early card.
        assert!(!early_skill_due(&live.blueprint, &live.run));
    }

    #[test]
    fn an_ask_read_after_a_change_cannot_be_approved() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (_, key, kept) = run_with_kept_skill(wt.path(), repo.path(), &store);
        let a = ::factory::skill_to_review(wt.path(), &store, &key).unwrap().unwrap();
        // A at review time, B as the card reads it.
        std::fs::write(&kept, "# Verify\n\nSomething else.\n").unwrap();
        let ask = skill_ask(&store, &key, wt.path(), a.clone(), None);
        assert!(ask.problem.is_some(), "{ask:?}");
        assert!(!ask.approvable());
        assert!(!ask_reusable(&ask, &a, &key, wt.path(), None), "read again next time");
        assert_eq!(early_approval(&a, Some(&ask)), EarlyApproval::Changed);
        // Back to A: what is shown is A, and may be approved.
        std::fs::write(&kept, "# Verify\n\nStart the app.\n").unwrap();
        let ask = skill_ask(&store, &key, wt.path(), a.clone(), None);
        assert_eq!((ask.problem.as_deref(), ask.text.as_str()), (None, "# Verify\n\nStart the app.\n"));
        assert!(ask.approvable());
        assert!(ask_reusable(&ask, &a, &key, wt.path(), None));
    }

    #[test]
    fn a_failed_read_gives_an_ask_that_cannot_be_approved() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (_, key, kept) = run_with_kept_skill(wt.path(), repo.path(), &store);
        let review = ::factory::skill_to_review(wt.path(), &store, &key).unwrap().unwrap();
        std::fs::remove_file(&kept).unwrap();
        let ask = skill_ask(&store, &key, wt.path(), review.clone(), None);
        let problem = ask.problem.clone().expect("the skill is gone");
        assert!(problem.starts_with("no verification skill"), "{problem}");
        assert!(ask.text.is_empty() && !ask.approvable());
        assert!(!ask_reusable(&ask, &review, &key, wt.path(), None));
    }

    #[test]
    fn a_review_naming_another_file_is_neither_shown_nor_approvable() {
        // A held run's review comes from its run.json: one pointing at any
        // file but the skill verify would use is not read at all.
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (_, key, _) = run_with_kept_skill(wt.path(), repo.path(), &store);
        let mut review = ::factory::skill_to_review(wt.path(), &store, &key).unwrap().unwrap();
        let other = data.path().join("Other.app");
        std::fs::write(&other, "#!/bin/sh\necho hi\n").unwrap();
        review.path = other.clone();
        let ask = skill_ask(&store, &key, wt.path(), review.clone(), None);
        let problem = ask.problem.clone().expect("refused");
        assert!(problem.contains("not the verification skill"), "{problem}");
        assert!(ask.text.is_empty() && !ask.approvable());
        // The right path but the other source: refused too.
        let mut swapped = ::factory::skill_to_review(wt.path(), &store, &key).unwrap().unwrap();
        swapped.source = "repo".into();
        assert!(!skill_ask(&store, &key, wt.path(), swapped, None).approvable());
    }

    #[test]
    fn early_approve_approves_only_the_skill_drawn() {
        let review = |fp: &str| ::factory::SkillReview {
            source: "kept".into(),
            path: "/s/SKILL.md".into(),
            fingerprint: fp.into(),
        };
        let ask = |fp: &str, problem: Option<&str>| SkillAsk {
            key: "k".into(),
            worktree: "/wt".into(),
            review: review(fp),
            base: None,
            diff: None,
            text: String::new(),
            cut: false,
            files: Vec::new(),
            problem: problem.map(str::to_string),
        };
        assert_eq!(early_approval(&review("a"), Some(&ask("a", None))), EarlyApproval::Approve);
        // A board read replaced it between the frame and the click.
        assert_eq!(early_approval(&review("a"), Some(&ask("b", None))), EarlyApproval::Changed);
        assert_eq!(early_approval(&review("a"), Some(&ask("a", Some("x")))), EarlyApproval::Changed);
        assert_eq!(early_approval(&review("a"), None), EarlyApproval::Gone);
    }

    #[test]
    fn a_repo_skills_ask_names_its_other_files() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let dir = wt.path().join("skills").join("verification");
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("SKILL.md"), "# Verify\n").unwrap();
        std::fs::write(dir.join("start.sh"), "npm start").unwrap();
        std::fs::write(dir.join("lib").join("a.sh"), "x").unwrap();
        let key = ::factory::repo_key(repo.path());
        let review = ::factory::skill_to_review(wt.path(), &store, &key).unwrap().unwrap();
        let ask = skill_ask(&store, &key, wt.path(), review, None);
        assert!(ask.approvable(), "{ask:?}");
        assert_eq!(ask.files, vec!["lib/a.sh".to_string(), "start.sh".to_string()]);
    }

    #[test]
    fn a_long_skill_is_shown_cut_at_a_whole_character() {
        let bytes = "abé".as_bytes();
        assert_eq!(head_text(bytes, 8), ("abé".to_string(), false));
        // `é` is two bytes: three bytes would cut it in two.
        assert_eq!(head_text(bytes, 3), ("ab".to_string(), true));
        assert_eq!(head_text(bytes, 4), ("abé".to_string(), false));
    }

    #[test]
    fn no_early_ask_once_verify_has_started() {
        let mut live = live_run("/wt", &[3]);
        assert!(early_skill_due(&live.blueprint, &live.run));
        // Its verify stage reached: a later verify re-run is the hold's.
        at_verify(&mut live);
        assert!(!early_skill_due(&live.blueprint, &live.run));
        live.run.state = RunState::Running { stage: "implement".into() };
        let mut back = live.run.attempts[0].clone();
        back.stage = "implement".into();
        live.run.attempts.push(back);
        assert!(!early_skill_due(&live.blueprint, &live.run), "after verify, back at implement");
    }

    #[test]
    fn no_early_ask_without_a_verify_stage() {
        let (wt, repo, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = skill_store(data.path());
        let (live, key, _) = run_with_kept_skill(wt.path(), repo.path(), &store);
        // The same run on a workflow that verifies is asked.
        assert!(early_skill_review(&live.blueprint, &live.run, wt.path(), &store, &key).unwrap().is_some());
        let mut bp = live.blueprint.clone();
        for stage in bp.stages.values_mut() {
            stage.verifies = false;
        }
        assert_eq!(bp.verify_stage(), None);
        assert!(!early_skill_due(&bp, &live.run));
        assert_eq!(early_skill_review(&bp, &live.run, wt.path(), &store, &key).unwrap(), None);
        // Nor once the run has ended, nor for a split idea, whose items
        // verify, nor for an item still waiting its turn.
        let ask = |state: RunState, item: Option<u32>| {
            let mut run = live.run.clone();
            run.state = state;
            run.item = item;
            early_skill_due(&live.blueprint, &run)
        };
        assert!(ask(RunState::Running { stage: "triage".into() }, None));
        assert!(ask(RunState::Queued { since: "1".into() }, None), "a run waiting for a slot");
        assert!(ask(RunState::Running { stage: "triage".into() }, Some(2)), "an item under way");
        assert!(!ask(RunState::Completed, None));
        assert!(!ask(RunState::Failed { stage: "triage".into(), reason: "x".into() }, None));
        assert!(!ask(RunState::Split { items: 2 }, None));
        assert!(!ask(RunState::Queued { since: "1".into() }, Some(2)));
        assert!(!ask(RunState::Held { on: 1 }, Some(2)));
    }

    #[test]
    fn the_runs_review_agent_wins_over_other() {
        let ready = ready_pr();
        assert!(has_review_stage(&ready));
        assert!(!has_review_stage(&Blueprint::builtin()));
        let claude = AgentKind::ClaudeCode;
        let agent_of = |bp: &Blueprint, stage: &str| stage_agent_named(bp, stage, &claude);
        // None: today's rule, the other agent.
        let other = with_review_agent(&ready, &claude, None);
        assert_eq!(agent_of(&other, "self_review"), AgentKind::Codex);
        // Same as the task.
        let same = with_review_agent(&ready, &claude, Some("same"));
        assert_eq!(agent_of(&same, "self_review"), AgentKind::ClaudeCode);
        assert_eq!(same.stage("self_review").unwrap().agent.as_deref(), Some("claude-code"));
        // A named agent.
        let codex = with_review_agent(&ready, &AgentKind::Codex, Some("codex"));
        assert_eq!(stage_agent_named(&codex, "self_review", &AgentKind::Codex), AgentKind::Codex);
        // Stages that aren't `other` keep their agent; the copy still loads
        // as a snapshot does.
        assert_eq!(agent_of(&same, "implement"), AgentKind::ClaudeCode);
        let no_files = |_: &str| -> std::io::Result<String> { Err(std::io::Error::other("no files")) };
        let yaml = same.to_yaml();
        assert!(Blueprint::parse(&yaml, &no_files).is_ok(), "{yaml}");
        // The workflow itself is untouched.
        assert_eq!(ready.stage("self_review").unwrap().agent.as_deref(), Some("other"));
    }

    #[test]
    fn refusal_follows_the_review_choice() {
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let never = |_: &AgentKind| false;
        let claude = AgentKind::ClaudeCode;
        let other = with_review_agent(&ready_pr(), &claude, None);
        let refused = workflow_refusal(&other, &claude, &no_codex, &never).expect("refused");
        assert!(refused.contains("self_review"), "{refused}");
        let same = with_review_agent(&ready_pr(), &claude, Some("same"));
        assert_eq!(workflow_refusal(&same, &claude, &no_codex, &never), None);
    }

    #[test]
    fn a_missing_stage_agent_refuses_the_run() {
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let never = |_: &AgentKind| false;
        assert_eq!(
            workflow_refusal(&ready_pr(), &AgentKind::ClaudeCode, &no_codex, &never),
            Some("self_review needs Codex, which isn't installed".to_string())
        );
        let all = |_: &AgentKind| true;
        assert_eq!(
            workflow_refusal(&ready_pr(), &AgentKind::ClaudeCode, &all, &never),
            None
        );
        // Request to PR names no agent: the task's own agent was checked
        // with the task.
        assert_eq!(
            workflow_refusal(
                &Blueprint::builtin(),
                &AgentKind::ClaudeCode,
                &no_codex,
                &never
            ),
            None
        );
    }

    #[test]
    fn unattended_workflow_refuses_an_agent_without_a_mode() {
        let all = |_: &AgentKind| true;
        let never = |_: &AgentKind| false;
        // Pretend Codex had no unattended mode.
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let mut bp = ready_pr();
        assert_eq!(
            refusal_with(&bp, &AgentKind::ClaudeCode, &all, &never, &no_codex),
            None,
            "a guarded run needs no unattended mode"
        );
        ::factory::edit::set_permissions(&mut bp, ::factory::Permissions::Unattended);
        assert_eq!(
            refusal_with(&bp, &AgentKind::ClaudeCode, &all, &never, &no_codex),
            Some("self_review needs Codex, which can't run unattended".to_string())
        );
        // An agent the factory cannot drive at all says so first.
        bp.stages.get_mut("implement").unwrap().agent = Some("aider".into());
        assert_eq!(
            workflow_refusal(&bp, &AgentKind::ClaudeCode, &all, &never),
            Some("implement needs aider, which the factory cannot run yet".to_string())
        );
        // Every agent the factory runs has an unattended mode.
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Pi] {
            let mut ready = ready_pr();
            ::factory::edit::set_permissions(&mut ready, ::factory::Permissions::Unattended);
            assert_eq!(workflow_refusal(&ready, &kind, &all, &never), None, "{kind}");
        }
    }

    #[test]
    fn an_overridden_stage_agent_refuses_the_run() {
        let all = |_: &AgentKind| true;
        let claude_overridden = |k: &AgentKind| *k == AgentKind::ClaudeCode;
        assert_eq!(
            workflow_refusal(&ready_pr(), &AgentKind::Codex, &all, &claude_overridden),
            Some(
                "self_review needs Claude Code, which the factory can't run with a custom launch command (Settings → Agents)"
                    .to_string()
            )
        );
        // On a Claude Code task the review runs on Codex.
        let codex_overridden = |k: &AgentKind| *k == AgentKind::Codex;
        assert_eq!(
            workflow_refusal(&ready_pr(), &AgentKind::ClaudeCode, &all, &codex_overridden),
            Some(
                "self_review needs Codex, which the factory can't run with a custom launch command (Settings → Agents)"
                    .to_string()
            )
        );
    }

    #[test]
    fn new_task_refuses_a_workflow_it_cannot_start_before_creating_anything() {
        let workflows = Blueprint::builtins();
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let all = |_: &AgentKind| true;
        let never = |_: &AgentKind| false;
        let claude = AgentKind::ClaudeCode;
        assert_eq!(
            factory_start_refusal(
                &workflows,
                "Request to Ready PR",
                &claude,
                None,
                &no_codex,
                &never
            ),
            Some("self_review needs Codex, which isn't installed".to_string())
        );
        // Reviewing with the task's own agent needs no Codex.
        assert_eq!(
            factory_start_refusal(&workflows, "Request to Ready PR", &claude, Some("same"), &no_codex, &never),
            None
        );
        assert_eq!(
            factory_start_refusal(&workflows, "Request to Ready PR", &claude, None, &all, &never),
            None
        );
        assert_eq!(
            factory_start_refusal(&workflows, "Request to PR", &claude, None, &no_codex, &never),
            None
        );
        assert_eq!(
            factory_start_refusal(&workflows, "Gone", &claude, None, &all, &never),
            Some("The factory workflow ‘Gone’ is not listed any more.".to_string())
        );
    }

    #[test]
    fn next_lets_the_review_choice_clear_a_refusal() {
        let workflows = Blueprint::builtins();
        let no_codex = |k: &AgentKind| *k != AgentKind::Codex;
        let no_claude = |k: &AgentKind| *k != AgentKind::ClaudeCode;
        let never = |_: &AgentKind| false;
        let claude = AgentKind::ClaudeCode;
        // The reviewer (Codex) is missing, but "Same as the task", picked on
        // the next step, clears it: Next goes on.
        assert_eq!(factory_next_refusal(&workflows, "Request to Ready PR", &claude, None, &no_codex, &never), None);
        // The task's own agent is missing: no review choice helps.
        let refused = factory_next_refusal(&workflows, "Request to Ready PR", &claude, None, &no_claude, &never);
        assert!(refused.is_some(), "{refused:?}");
        // Create still refuses the run the choice left refused.
        assert!(factory_start_refusal(&workflows, "Request to Ready PR", &claude, None, &no_codex, &never).is_some());
    }

    #[test]
    fn review_agent_options_lead_with_other_and_same() {
        let installed = [
            AgentKind::ClaudeCode,
            AgentKind::OpenCode,
            AgentKind::Codex,
            AgentKind::Grok,
            AgentKind::Antigravity,
        ];
        assert_eq!(
            review_agent_options(&installed),
            vec![
                (None, "Other agent".to_string()),
                (Some("same".to_string()), "Same as the task".to_string()),
                (Some("claude-code".to_string()), agent_display(&AgentKind::ClaudeCode)),
                (Some("codex".to_string()), agent_display(&AgentKind::Codex)),
                (Some("antigravity".to_string()), agent_display(&AgentKind::Antigravity)),
            ]
        );
        // Not installed: not listed.
        let options = review_agent_options(&[AgentKind::ClaudeCode]);
        assert!(!options.iter().any(|(choice, _)| choice.as_deref() == Some("antigravity")));
    }

    #[test]
    fn the_picker_starts_on_the_last_workflow_still_listed() {
        let listed = ["Request to PR", "Request to Ready PR", "Mine"];
        assert_eq!(
            initial_workflow(Some("Request to Ready PR"), &listed),
            "Request to Ready PR"
        );
        assert_eq!(initial_workflow(Some("Mine"), &listed), "Mine");
        assert_eq!(initial_workflow(Some("Gone"), &listed), "Request to PR");
        assert_eq!(initial_workflow(None, &listed), "Request to PR");
    }

    fn task(slug: &str, members: usize, archived: bool) -> worktrees::Task {
        worktrees::Task {
            archived_at: None,
            id: slug.to_string(),
            name: slug.to_string(),
            slug: slug.to_string(),
            home_repo: "app".to_string(),
            members: (0..members)
                .map(|i| worktrees::TaskMember {
                    repo: if i == 0 {
                        "app".to_string()
                    } else {
                        format!("lib{i}")
                    },
                    worktree_id: format!("{slug}-wt{i}"),
                    path: Path::new("/wt").join(slug).join(i.to_string()),
                    branch: slug.to_string(),
                })
                .collect(),
            agent_kind: AgentKind::ClaudeCode,
            created_at: "1".to_string(),
            archived,
        }
    }

    #[test]
    fn resumable_runs_reload_from_disk() {
        use ::factory::RunState;
        let root = tempfile::tempdir().unwrap();
        let bp = ::factory::Blueprint::builtin();
        let save = |slug: &str, id: &str, created: &str, state: RunState| {
            let (mut run, _) = ::factory::Run::start(id, slug, "Add CSV export", &bp, BTreeMap::new(), created);
            run.state = state;
            ::factory::save_run(&::factory::runs_dir(root.path(), slug), &run).unwrap();
        };
        let running = || RunState::Running {
            stage: "triage".into(),
        };
        let failed = || RunState::Failed {
            stage: "triage".into(),
            reason: "no".into(),
        };
        // The newest run of each task, unless it completed.
        save("one", "run-1", "1764150000", RunState::Completed);
        save("one", "run-2", "1764150001", running());
        save("fail", "run-3", "1764150000", failed());
        save(
            "ask",
            "run-4",
            "1764150000",
            RunState::NeedsYou {
                stage: "triage".into(),
                question: "Which?".into(),
            },
        );
        save("done", "run-5", "1764150000", failed());
        save("done", "run-6", "1764150001", RunState::Completed);
        // Never resumed: an archived task, and a multi-project task.
        save("old", "run-7", "1764150000", running());
        save("multi", "run-8", "1764150000", running());
        let tasks = [
            task("one", 1, false),
            task("fail", 1, false),
            task("ask", 1, false),
            task("done", 1, false),
            task("old", 1, true),
            task("multi", 2, false),
        ];

        let runs = resumable_runs(root.path(), &tasks);
        let ids: Vec<(&str, &str)> = runs
            .iter()
            .map(|(slug, run)| (slug.as_str(), run.id.as_str()))
            .collect();
        assert_eq!(ids, [("one", "run-2"), ("fail", "run-3"), ("ask", "run-4")]);
    }

    #[test]
    fn the_queue_rebuilds_from_run_files() {
        use ::factory::RunState;
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let bp = ::factory::Blueprint::builtin();
        let save = |slug: &str, id: &str, created: &str, state: RunState, idea: Option<(&str, u32)>| {
            let (mut run, _) = ::factory::Run::start(id, slug, "Add CSV export", &bp, BTreeMap::new(), created);
            // A running stage has its tab, or the load parks it as cut short.
            if matches!(state, RunState::Running { .. }) {
                run.current_mut().unwrap().tab_id = Some(7);
            }
            run.state = state;
            if let Some((parent, k)) = idea {
                run.parent = Some(parent.to_string());
                run.item = Some(k);
            }
            ::factory::save_run(&::factory::runs_dir(&tasks_root, slug), &run).unwrap();
            run
        };
        let queued = |since: &str| RunState::Queued { since: since.into() };
        // Mid-chain: an idea whose item 1 runs and item 2 waits on it.
        let saved = [
            save("chain", "chain", "1764150000", RunState::Split { items: 2 }, None),
            save("chain", "chain-1", "1764150001", RunState::Running { stage: "triage".into() }, Some(("chain", 1))),
            save("chain", "chain-2", "1764150001", RunState::Held { on: 1 }, Some(("chain", 2))),
            // Another idea, its item 1 queued, later than ...
            save("other", "other", "1764150000", RunState::Split { items: 2 }, None),
            save("other", "other-1", "1764150002", queued("1764150007"), Some(("other", 1))),
            save("other", "other-2", "1764150002", RunState::Held { on: 1 }, Some(("other", 2))),
            // ... a plain run queued as it resumed: created after other-1,
            // queued before it.
            save("plain", "plain", "1764150005", queued("1764150003"), None),
            // An idea whose item 1 failed and item 2 waits on it: item 1 is
            // neither active nor the newest, and still comes back to retry.
            save("stuck", "stuck", "1764150000", RunState::Split { items: 2 }, None),
            save(
                "stuck",
                "stuck-1",
                "1764150001",
                RunState::Failed { stage: "triage".into(), reason: "no".into() },
                Some(("stuck", 1)),
            ),
            save("stuck", "stuck-2", "1764150001", RunState::Held { on: 1 }, Some(("stuck", 2))),
        ];
        let tasks = [
            task("chain", 1, false),
            task("other", 1, false),
            task("plain", 1, false),
            task("stuck", 1, false),
        ];

        let (state, _) = FactoryState::load(data.path(), &tasks);
        let mut ids: Vec<&str> = state.runs.keys().map(String::as_str).collect();
        ids.sort();
        assert_eq!(
            ids,
            ["chain", "chain-1", "chain-2", "other", "other-1", "other-2", "plain", "stuck", "stuck-1", "stuck-2"]
        );
        for run in &saved {
            assert_eq!(state.runs[&run.id].run.state, run.state, "{}", run.id);
        }
        let runs: Vec<CapRun> = state
            .runs
            .values()
            .filter(|l| l.held())
            .map(|l| (&l.run, &l.blueprint))
            .collect();
        // The running item takes one slot; the queue keeps its order.
        assert!(queue_next(&runs, 1, &Default::default(), |_, _| None).is_empty());
        assert_eq!(queue_next(&runs, 2, &Default::default(), |_, _| None), ["plain"]);
        assert_eq!(queue_next(&runs, 3, &Default::default(), |_, _| None), ["plain", "other-1"]);
    }

    /// A live run of the builtin blueprint in `cwd`, running its first
    /// stage, with one attempt of that stage per tab in `tabs`.
    fn live_run(cwd: &str, tabs: &[u64]) -> LiveRun {
        let bp = ::factory::Blueprint::builtin();
        let (mut run, _) = ::factory::Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        run.attempts[0].tab_id = tabs.first().copied();
        for (i, tab) in tabs.iter().enumerate().skip(1) {
            let mut attempt = run.attempts[0].clone();
            attempt.attempt = i as u32 + 1;
            attempt.tab_id = Some(*tab);
            run.attempts.push(attempt);
        }
        LiveRun {
            run,
            blueprint: bp,
            blueprint_broken: false,
            task_slug: "t1".into(),
            cwd: PathBuf::from(cwd),
            member_key: "task:t1:member:w1".into(),
            probe: ::factory::ResultProbe::new(),
            idle_since: None,
            launched_at: None,
            seen_record: false,
            reloaded: false,
            lease: None,
            typing_answer: None,
            ended_at: None,
            ci_watch: None,
            watching: None,
            preparing: None,
            watch: ScreenWatch::default(),
            limit: LimitWait::default(),
            resend: None,
            skills: None,
        }
    }

    #[test]
    fn verify_launch_sets_skills_and_port_inputs() {
        let wt = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let store = skill_store(data.path());
        let mut live = live_run(wt.path().to_str().unwrap(), &[3]);
        assert_eq!(live.blueprint.verify_stage(), Some("verify"));
        // Another stage is handed nothing.
        prepare_verify_launch(&mut live, "triage", &store, Some(repo.path())).unwrap();
        assert!(live.skills.is_none());
        assert!(!live.run.current().unwrap().inputs.contains_key("skills"));
        // A verify attempt whose `skills` input still holds what the stage
        // before it left there.
        let mut attempt = live.run.attempts[0].clone();
        attempt.stage = "verify".into();
        attempt.inputs.insert("skills".into(), "stale implement outputs".into());
        live.run.attempts.push(attempt);
        prepare_verify_launch(&mut live, "verify", &store, Some(repo.path())).unwrap();
        let prepared = live.skills.clone().expect("kept for after the stage");
        assert_eq!(prepared.source, ::factory::SkillSource::Draft);
        let copy = wt.path().join(".harness").join("skills").join("verify").join("SKILL.md");
        assert_eq!(prepared.verify, copy);
        assert!(prepared.verify.is_file() && prepared.merge_risk.is_file());
        let skills = live.run.current().unwrap().inputs["skills"].clone();
        let lines: Vec<&str> = skills.lines().collect();
        assert_eq!(lines.len(), 3, "{skills}");
        assert_eq!(
            lines[0],
            format!(
                "verification skill: {} (a draft: complete it as you learn the app)",
                prepared.verify.display()
            )
        );
        assert_eq!(lines[1], format!("merge-risk skill: {}", prepared.merge_risk.display()));
        let port: u16 = lines[2].strip_prefix("port: ").unwrap().parse().unwrap();
        assert_ne!(port, 0);
        // The prompt shows them, not the stale text.
        let prompt = ::factory::render_stage_prompt(
            &live.blueprint,
            &live.run,
            live.run.current().unwrap(),
            Path::new("/r.json"),
        );
        assert!(prompt.contains(&skills), "{prompt}");
        assert!(!prompt.contains("stale implement outputs"));
        // Kept skills are keyed by the repo, not the worktree. One no run
        // has proven is still a draft to complete.
        let key = ::factory::repo_key(repo.path());
        let kept_dir = store.join(&key).join("verify");
        std::fs::create_dir_all(&kept_dir).unwrap();
        std::fs::write(kept_dir.join("SKILL.md"), "kept").unwrap();
        // Not handed over until the owner approves it as it is.
        let before = live.run.current().unwrap().inputs["skills"].clone();
        let review = prepare_verify_launch(&mut live, "verify", &store, Some(repo.path()))
            .unwrap()
            .expect("a kept skill to approve");
        assert_eq!((review.source.as_str(), review.path.as_path()), ("kept", kept_dir.join("SKILL.md").as_path()));
        assert_eq!(live.run.current().unwrap().inputs["skills"], before, "nothing handed");
        assert!(::factory::approve_skill(&store, &key, &review).unwrap());
        assert_eq!(prepare_verify_launch(&mut live, "verify", &store, Some(repo.path())), Ok(None));
        assert_eq!(live.skills.as_ref().unwrap().source, ::factory::SkillSource::Kept);
        let skills = &live.run.current().unwrap().inputs["skills"];
        assert!(skills.contains("(a draft: complete it as you learn the app)"), "{skills}");
        // A proven one is kept as it is.
        std::fs::write(kept_dir.join("meta.json"), "{\"proven\": true}").unwrap();
        prepare_verify_launch(&mut live, "verify", &store, Some(repo.path())).unwrap();
        assert_eq!(live.skills.as_ref().unwrap().source, ::factory::SkillSource::Kept);
        let skills = &live.run.current().unwrap().inputs["skills"];
        assert!(skills.contains("(kept by openOrchestra)"), "{skills}");
        // The repo's own skill, handed where it is in the worktree.
        let own = wt.path().join("skills").join("verification").join("SKILL.md");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "own").unwrap();
        let review = prepare_verify_launch(&mut live, "verify", &store, Some(repo.path()))
            .unwrap()
            .expect("the repo's own skill to approve");
        assert_eq!((review.source.as_str(), review.path.as_path()), ("repo", own.as_path()));
        assert!(::factory::approve_skill(&store, &key, &review).unwrap());
        prepare_verify_launch(&mut live, "verify", &store, Some(repo.path())).unwrap();
        let prepared = live.skills.clone().unwrap();
        assert_eq!(prepared.verify, own);
        let skills = &live.run.current().unwrap().inputs["skills"];
        assert!(
            skills.starts_with(&format!(
                "verification skill: {} (the repo's own; don't change it)\n",
                prepared.verify.display()
            )),
            "{skills}"
        );
        // No known repo: the stage fails with the reason.
        let err = prepare_verify_launch(&mut live, "verify", &store, None).unwrap_err();
        assert!(err.starts_with("could not prepare the verify skills ("), "{err}");
    }

    #[test]
    fn a_factory_run_owns_every_tab_its_attempts_opened() {
        let runs = [live_run("/wt/a", &[3, 7]), live_run("/wt/b", &[9])];
        let wt_a = Path::new("/wt/a");
        // An earlier attempt's tab too: its end of turn can arrive late.
        assert!(owns_tab(&runs, wt_a, Some(3)));
        assert!(owns_tab(&runs, wt_a, Some(7)));
        assert!(!owns_tab(&runs, wt_a, Some(9)), "another worktree's tab");
        assert!(!owns_tab(&runs, wt_a, Some(4)));
        assert!(!owns_tab(&runs, wt_a, None));
        assert!(owns_tab(&runs, Path::new("/wt/b"), Some(9)));
    }

    #[test]
    fn a_finished_runs_tabs_alert_again() {
        let root = Path::new("/wt/a");
        let mut live = live_run("/wt/a", &[3]);
        assert!(owns_tab([&live], root, Some(3)), "running: the run's business");
        live.run.state = RunState::NeedsYou {
            stage: "triage".into(),
            question: "q".into(),
        };
        assert!(owns_tab([&live], root, Some(3)), "parked is still active");
        live.run.state = RunState::Completed;
        assert!(!owns_tab([&live], root, Some(3)), "completed: an ordinary tab");
        live.ended_at = Some(Instant::now());
        assert!(owns_tab([&live], root, Some(3)), "just ended: still the run's");
        live.ended_at = None;
        live.run.state = RunState::Failed {
            stage: "triage".into(),
            reason: "x".into(),
        };
        assert!(!owns_tab([&live], root, Some(3)), "failed: an ordinary tab");
    }

    #[test]
    fn a_tab_is_finished_once_its_attempt_is() {
        let root = Path::new("/wt/a");
        // A stalled attempt 3, replaced by attempt 7 that is still running.
        let mut live = live_run("/wt/a", &[3, 7]);
        assert!(finished_tab([&live], root, Some(3)), "a later attempt began");
        assert!(!finished_tab([&live], root, Some(7)));
        live.run.attempts[1].result = Some(::factory::StageResult::Ask { question: "q".into() });
        assert!(!finished_tab([&live], root, Some(7)), "asking: waits on you");
        live.run.attempts[1].result = Some(::factory::StageResult::Fail { reason: "x".into() });
        assert!(finished_tab([&live], root, Some(7)), "its result is in");
        assert!(!finished_tab([&live], Path::new("/wt/b"), Some(7)));
        assert!(!finished_tab([&live], root, Some(9)), "not a stage tab");
        assert!(!finished_tab([&live], root, None));
    }

    #[test]
    fn a_stage_tabs_finished_alert_waits_out_a_grace_after_its_run_ends() {
        let now = Instant::now();
        let ago = |secs| now.checked_sub(Duration::from_secs(secs));
        assert!(finished_alert_muted(true, None, now), "active");
        assert!(finished_alert_muted(false, ago(30), now), "ended 30 s ago");
        assert!(!finished_alert_muted(false, ago(200), now), "ended 200 s ago");
        assert!(!finished_alert_muted(false, None, now), "ended before this instance saw it");
    }

    #[test]
    fn stage_tabs_are_titled_by_stage_and_ticked_once_finished() {
        let mut live = live_run("/wt/a", &[3, 7]);
        let mut tabless = live.run.attempts[0].clone();
        tabless.tab_id = None;
        live.run.attempts.insert(0, tabless);
        assert_eq!(
            stage_tab_titles(&live.run, &live.blueprint, &AgentKind::Codex),
            [
                (3, "✓ Codex · triage".to_string()),
                (7, "Codex · triage".to_string()),
            ],
            "an attempt with no tab yet is left out"
        );
    }

    #[test]
    fn stage_titles_use_the_stage_agent() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let (mut run, _) =
            ::factory::Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        let mut implement = run.attempts[0].clone();
        implement.stage = "implement".into();
        implement.tab_id = Some(3);
        let mut review = implement.clone();
        review.stage = "self_review".into();
        review.tab_id = Some(7);
        run.attempts = vec![implement, review];
        assert_eq!(
            stage_tab_titles(&run, &bp, &AgentKind::ClaudeCode),
            [
                (3, "✓ Claude · implement".to_string()),
                (7, "Codex · self_review".to_string()),
            ]
        );
    }

    #[test]
    fn factory_request_lists_images() {
        let images = [PathBuf::from("/oo/tasks/t/attachments/bug.png")];
        assert_eq!(
            factory_request("Fix the header", &images),
            "Fix the header\n\n## Attached images\n- /oo/tasks/t/attachments/bug.png\n"
        );
        assert_eq!(factory_request("Fix the header", &[]), "Fix the header");
    }

    /// A forge whose PR head reads answer `head`, recording each mark-ready.
    struct ReadyForge {
        head: Result<Option<String>, forge::ForgeError>,
        marked: std::sync::atomic::AtomicUsize,
    }

    impl Forge for ReadyForge {
        fn available(&self) -> bool {
            true
        }
        fn pr_for_branch(&self, _: &Path, _: &str) -> Result<Option<forge::PrInfo>, forge::ForgeError> {
            panic!("no branch lookups")
        }
        fn checks_for_branch(&self, _: &Path, _: &str) -> Result<Vec<forge::CheckRun>, forge::ForgeError> {
            panic!("no branch checks")
        }
        fn create_pr(&self, _: &Path, _: &forge::CreatePrRequest) -> Result<forge::PrInfo, forge::ForgeError> {
            panic!("no PR is opened")
        }
        fn pr_head_checks(&self, _: &Path, _: &str) -> Result<Option<forge::HeadChecks>, forge::ForgeError> {
            self.head.clone().map(|head| {
                head.map(|head| forge::HeadChecks {
                    head,
                    base: "main".into(),
                    state: forge::PrState::Draft,
                    mergeable: None,
                    checks: Vec::new(),
                })
            })
        }
        fn mark_ready(&self, _: &Path, _: &str) -> Result<(), forge::ForgeError> {
            self.marked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn a_run_marks_its_pr_ready_only_while_github_s_head_is_the_green_commit() {
        let forge = |head| ReadyForge { head, marked: Default::default() };
        let marked = |f: &ReadyForge| f.marked.load(std::sync::atomic::Ordering::SeqCst);
        let cwd = Path::new("/w");
        let same = forge(Ok(Some("c1".into())));
        assert_eq!(ready_at_head(&same, cwd, PR_URL, Some("c1")), Ok(()));
        assert_eq!(marked(&same), 1);
        for head in [
            Ok(Some("c2".to_string())),
            Ok(None),
            Err(forge::ForgeError::CommandFailed { message: "HTTP 502".into() }),
        ] {
            let f = forge(head.clone());
            assert!(ready_at_head(&f, cwd, PR_URL, Some("c1")).is_err(), "{head:?}");
            assert_eq!(marked(&f), 0, "{head:?}: nothing marked ready");
        }
        let moved = forge(Ok(Some("c2".into())));
        assert_eq!(ready_at_head(&moved, cwd, PR_URL, Some("c1")), Err(READY_HEAD_MOVED.to_string()));
        // No green commit on record is never a match, even for an empty head.
        let empty = forge(Ok(Some(String::new())));
        assert_eq!(ready_at_head(&empty, cwd, PR_URL, Some("")), Err(READY_HEAD_MOVED.to_string()));
        assert_eq!(marked(&empty), 0);
        // The owner's own Mark ready on a held run waits for no head.
        let held = forge(Err(forge::ForgeError::Unavailable));
        assert_eq!(ready_at_head(&held, cwd, PR_URL, None), Ok(()));
        assert_eq!(marked(&held), 1);
    }

    #[test]
    fn restack_runs_only_in_a_worktree_config_a_run_of_its_task_recorded() {
        use super::super::factory_link::{CONFIG_CHANGED_NOTE, config_state, tests::Fixture};
        let f = Fixture::new();
        let own = f.link().own_git_dir().unwrap();
        let none = config_state(&own);
        // No record, and no config of the worktree's own.
        assert!(restack_link(Some(&f.repo), &f.wt, &[]).is_ok());
        // As recorded.
        let link = restack_link(Some(&f.repo), &f.wt, &["sha256:other".into(), none.clone()]).unwrap();
        assert_eq!(link.check(), Ok(()));
        // Changed since: refused before any git runs, and a change during
        // the Restack stops its next git.
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = x\n").unwrap();
        assert_eq!(link.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        assert_eq!(
            restack_link(Some(&f.repo), &f.wt, std::slice::from_ref(&none)).err().as_deref(),
            Some(CONFIG_CHANGED_NOTE)
        );
        // With no record, the worktree may have none.
        assert_eq!(restack_link(Some(&f.repo), &f.wt, &[]).err().as_deref(), Some(CONFIG_CHANGED_NOTE));
    }

    /// A runner whose first command changes the worktree's own git config
    /// (in `own`, its git dir), as a change made while a job runs; every
    /// command answers `out`.
    #[derive(Clone)]
    struct ConfigChanges {
        own: PathBuf,
        out: &'static str,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// The command (counted from 0) that changes it.
        at: usize,
    }

    impl ConfigChanges {
        fn new(own: PathBuf, out: &'static str) -> Self {
            ConfigChanges { own, out, calls: Default::default(), at: 0 }
        }

        /// Changing it at command `at` instead of the first.
        fn at(self, at: usize) -> Self {
            ConfigChanges { at, ..self }
        }

        fn run(&self) -> (Option<i32>, String) {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == self.at {
                std::fs::write(self.own.join("config.worktree"), "[user]\n\tname = x\n").unwrap();
            }
            (Some(0), self.out.to_string())
        }
    }

    impl worktrees::CommandRunner for ConfigChanges {
        fn run(&self, _: Option<&Path>, _: &str, _: &[&str]) -> std::io::Result<worktrees::CommandOutput> {
            let (status, stdout) = ConfigChanges::run(self);
            Ok(worktrees::CommandOutput { status, stdout, stderr: String::new() })
        }
    }

    impl forge::CommandRunner for ConfigChanges {
        fn run(&self, _: Option<&Path>, _: &str, _: &[&str]) -> std::io::Result<forge::CommandOutput> {
            let (status, stdout) = ConfigChanges::run(self);
            Ok(forge::CommandOutput { status, stdout, stderr: String::new() })
        }
    }

    /// A running run, its worktree's link with the run's record of its
    /// own git config, and that git dir.
    fn recorded(f: &super::super::factory_link::tests::Fixture) -> (Run, std::sync::Arc<GitLink>, PathBuf) {
        let bp = Blueprint::builtin();
        let mut run = Run::start("r1", "t1", "x", &bp, Default::default(), "2026-12-05T00:00:00Z").0;
        let own = f.link().own_git_dir().unwrap();
        run.git_config = Some(super::super::factory_link::config_state(&own));
        let link = expect_link(Some(&f.repo), &f.wt, run.git_config.clone()).unwrap();
        (run, link, own)
    }

    /// `run` failed for `note` in `wt`: stopped for its git config, the
    /// refusal claimed.
    fn stopped_for_config(mut run: Run, wt: &Path, note: &str) {
        use super::super::factory_link::{CONFIG_CHANGED_NOTE, take_config_refusal};
        assert_eq!(note, CONFIG_CHANGED_NOTE);
        foreman_fail(&mut run, wt, note, "1");
        assert!(run.stopped_for_git_config(), "Retry may take the new config");
        assert!(!take_config_refusal(wt), "the refusal was claimed");
    }

    #[test]
    fn a_git_config_change_during_a_ci_watch_stops_it_for_the_config() {
        use super::super::factory_link::tests::Fixture;
        let f = Fixture::new();
        // While the PR's checks are read.
        let (run, link, own) = recorded(&f);
        let runner = Linked::new(ConfigChanges::new(own.clone(), "gh version 2"), link.clone());
        let answer = ci_poll_read(&link, runner, &f.wt, PR_URL);
        let (decision, _) = ci_poll_decision(Some(answer), "c1", std::time::Duration::ZERO, true);
        let CiDecision::Stop(note) = decision else {
            panic!("the watch goes on: {decision:?}");
        };
        stopped_for_config(run, &f.wt, &note);
        // Between two polls: nothing runs, and the run stops for the config.
        let f = Fixture::new();
        let (run, link, own) = recorded(&f);
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = x\n").unwrap();
        let runner = ConfigChanges::new(own.clone(), "gh version 2");
        runner.calls.store(1, std::sync::atomic::Ordering::SeqCst);
        let answer = ci_poll_read(&link, Linked::new(runner.clone(), link.clone()), &f.wt, PR_URL);
        let (decision, _) = ci_poll_decision(Some(answer), "c1", std::time::Duration::ZERO, true);
        assert_eq!(runner.calls.load(std::sync::atomic::Ordering::SeqCst), 1, "no command ran");
        let CiDecision::Stop(note) = decision else {
            panic!("the watch goes on: {decision:?}");
        };
        stopped_for_config(run, &f.wt, &note);
        // While a red watch's failed logs are read.
        let f = Fixture::new();
        let (run, link, own) = recorded(&f);
        let runner = Linked::new(ConfigChanges::new(own, "gh version 2"), link.clone());
        let failed = [forge::CheckDetail {
            name: "test".into(),
            status: forge::CheckStatus::Fail,
            url: Some("https://github.com/o/r/actions/runs/7/job/8".into()),
        }];
        let note = ci_poll_failures(&link, runner, &f.wt, &failed).unwrap_err();
        stopped_for_config(run, &f.wt, &note);
    }

    #[test]
    fn a_git_config_change_during_deliver_stops_it_for_the_config() {
        use super::super::factory_link::tests::Fixture;
        let f = Fixture::new();
        let (run, link, own) = recorded(&f);
        let runner = Linked::new(ConfigChanges::new(own, "abc123\n"), link.clone());
        let read = deliver_reads(&link, &runner, &f.wt, true, Some("main"), Some(PR_URL));
        stopped_for_config(run, &f.wt, &read.expect_err("deliver goes on"));
    }

    #[test]
    fn a_retry_that_takes_the_git_config_keeps_checking_it() {
        use super::super::factory_link::{CONFIG_CHANGED_NOTE, config_state, tests::Fixture};
        let bp = Blueprint::builtin();
        let f = Fixture::new();
        let (mut run, link, own) = recorded(&f);
        // Stopped for a change, and retried by the owner.
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = a\n").unwrap();
        assert_eq!(link.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        foreman_fail(&mut run, &f.wt, CONFIG_CHANGED_NOTE, "1");
        assert!(retry_takes_git_config(&run));
        // The config as it is now, read before the retried stage runs, is
        // its record.
        let now = current_git_config(Some(&f.repo), &f.wt).unwrap();
        assert_eq!(now, config_state(&own));
        run.retry(&bp, None, "2");
        run.git_config = Some(now);
        // A second change between stages is refused at the next one's start.
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = b\n").unwrap();
        let link = expect_link(Some(&f.repo), &f.wt, run.git_config.clone()).unwrap();
        assert_eq!(link.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        stopped_for_config(run, &f.wt, CONFIG_CHANGED_NOTE);
    }

    #[test]
    fn a_chain_takes_the_git_config_its_item_s_retry_took() {
        let bp = Blueprint::builtin();
        let start = |id: &str| Run::start(id, "t1", "x", &bp, Default::default(), "1").0;
        let mut idea = start("idea");
        idea.git_config = Some("sha256:old".into());
        let mut items: Vec<Run> = ["i1", "i2", "i3"].iter().map(|id| start(id)).collect();
        for item in items.iter_mut() {
            item.git_config = Some("sha256:old".into());
        }
        items[0].state = RunState::Completed;
        accept_chain_git_config(&mut idea, &mut items, "sha256:new");
        assert_eq!(idea.git_config.as_deref(), Some("sha256:new"));
        let records: Vec<Option<&str>> = items.iter().map(|r| r.git_config.as_deref()).collect();
        assert_eq!(records, [Some("sha256:old"), Some("sha256:new"), Some("sha256:new")]);
    }

    #[test]
    fn a_job_of_a_run_with_no_git_config_record_takes_it_for_none() {
        use super::super::factory_link::{CONFIG_CHANGED_NOTE, tests::Fixture};
        let f = Fixture::new();
        let own = f.link().own_git_dir().unwrap();
        let link = expect_link(Some(&f.repo), &f.wt, None).unwrap();
        assert_eq!(link.check(), Ok(()));
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = x\n").unwrap();
        assert_eq!(link.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        assert!(super::super::factory_link::take_config_refusal(&f.wt));
        // A config already there when the job starts is refused too: a run
        // with no record has none to compare with, so it takes none.
        let f = Fixture::new();
        let own = f.link().own_git_dir().unwrap();
        std::fs::write(own.join("config.worktree"), "[user]\n\tname = x\n").unwrap();
        let refused = expect_link(Some(&f.repo), &f.wt, None).and_then(|link| link.check());
        assert_eq!(refused, Err(CONFIG_CHANGED_NOTE.to_string()));
        let bp = Blueprint::builtin();
        let run = Run::start("r1", "t1", "x", &bp, Default::default(), "2026-12-05T00:00:00Z").0;
        stopped_for_config(run, &f.wt, CONFIG_CHANGED_NOTE);
    }

    #[test]
    fn a_git_config_change_while_a_split_reads_its_base_stops_it_for_the_config() {
        use super::super::factory_link::tests::Fixture;
        let f = Fixture::new();
        let (run, link, own) = recorded(&f);
        let runner = Linked::new(ConfigChanges::new(own, "main\n"), link.clone());
        let note = split_default_ref(&link, runner, &f.wt).expect_err("the split goes on");
        stopped_for_config(run, &f.wt, &note);
    }

    #[test]
    fn a_git_config_change_while_verify_is_read_after_stops_it_for_the_config() {
        use super::super::factory_link::tests::Fixture;
        let f = Fixture::new();
        let (run, link, own) = recorded(&f);
        let runner = Linked::new(ConfigChanges::new(own, ""), link.clone());
        let done = after_verify_guarded(&link, &runner, &f.wt, Some("main"), None, true, &[]);
        let Err(note) = done else {
            panic!("the verify step goes on");
        };
        stopped_for_config(run, &f.wt, &note);
    }

    #[test]
    fn a_git_config_change_while_a_ci_watch_starts_stops_it_for_the_config() {
        use super::super::factory_link::tests::Fixture;
        // While the PR is read (command 1, after `gh --version`): a merged
        // PR read then is no reason to skip the stop.
        const MERGED: &str = r#"{"headRefOid":"c1","baseRefName":"main","state":"MERGED"}"#;
        const OPEN: &str = r#"{"headRefOid":"c1","baseRefName":"main","state":"OPEN"}"#;
        for (out, at) in [(MERGED, 1), (OPEN, 1), (OPEN, 2), (OPEN, 3)] {
            let f = Fixture::new();
            let (run, link, own) = recorded(&f);
            let runner = Linked::new(ConfigChanges::new(own, out).at(at), link.clone());
            let start = watch_start(link.clone(), runner, &f.wt, PR_URL, |_| Ok("c1".to_string()));
            let WatchStart::Failed(note) = start else {
                panic!("the watch starts ({out}, command {at})");
            };
            stopped_for_config(run, &f.wt, &note);
        }
    }

    #[test]
    fn a_stage_launches_only_on_an_agent_the_factory_runs() {
        let bp = Blueprint::builtin();
        let mut run = Run::start("r1", "t1", "x", &bp, Default::default(), "2026-12-05T00:00:00Z").0;
        let stage = run.current().unwrap().stage.clone();
        let launch = |run: &Run, task: &AgentKind| stage_launch_agent(&bp, run, &stage, task);
        assert!(launch(&run, &AgentKind::ClaudeCode).is_ok());
        assert!(launch(&run, &AgentKind::Other("/bin/sh".into())).is_err());
        let mut switch = |to: &str| {
            run.attempts.last_mut().unwrap().switch =
                Some(::factory::AgentSwitch { from: "claude-code".into(), to: to.into() });
            launch(&run, &AgentKind::ClaudeCode).map(|(kind, _)| kind)
        };
        assert_eq!(switch("codex"), Ok(AgentKind::Codex));
        for to in ["/bin/sh", "../x", "aider", "grok", "kimi", "other", ""] {
            assert!(switch(to).is_err(), "{to:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_run_whose_lease_cannot_be_probed_is_not_written_or_taken_over() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        let run = Run::start("r1", "t1", "x", &Blueprint::builtin(), Default::default(), "1").0;
        ::factory::save_run(&runs, &run).unwrap();
        assert!(lease_free(&runs, "r1"), "never leased");
        // A link at the lock, to a lock no one holds: not followed, and the
        // run is not written.
        let elsewhere = tmp.path().join("elsewhere.lock");
        std::fs::write(&elsewhere, "").unwrap();
        symlink(&elsewhere, runs.join("r1").join("run.lock")).unwrap();
        assert!(!lease_free(&runs, "r1"));
        let ask = |id: &str| UnheldRequest {
            dirs: BTreeMap::from([(
                runs.clone(),
                vec![UnheldAsk { id: id.into(), cwd: tmp.path().into(), member_key: "k".into() }],
            )]),
            has_tmux: false,
        };
        let read = read_unheld(ask("r1"));
        assert!(!read.free.contains("r1") && !read.gone.contains("r1"));
        // A pipe at the lock: refused at once.
        std::fs::remove_file(runs.join("r1").join("run.lock")).unwrap();
        let c = std::ffi::CString::new(runs.join("r1").join("run.lock").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = runs.clone();
        std::thread::spawn(move || tx.send(lease_free(&dir, "r1")).ok());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(false));
        // A dangling link at run.json is not a run that went away.
        let mut other = run.clone();
        other.id = "r2".into();
        ::factory::save_run(&runs, &other).unwrap();
        std::fs::remove_file(runs.join("r2").join("run.json")).unwrap();
        symlink(tmp.path().join("nowhere"), runs.join("r2").join("run.json")).unwrap();
        assert!(!read_unheld(ask("r2")).gone.contains("r2"));
        // A run.json that is gone is.
        std::fs::remove_file(runs.join("r2").join("run.json")).unwrap();
        assert!(read_unheld(ask("r2")).gone.contains("r2"));
    }

    #[test]
    fn only_the_app_s_own_git_config_refusal_lets_retry_take_the_new_one() {
        use super::super::factory_link::{CONFIG_CHANGED_NOTE, tests::Fixture};
        let bp = Blueprint::builtin();
        let start = || Run::start("r1", "t1", "x", &bp, Default::default(), "2026-12-05T00:00:00Z").0;
        let f = Fixture::new();
        // A stage that fails in the note's words, whole or wrapped, is not
        // stopped for its git config.
        for reason in [CONFIG_CHANGED_NOTE.to_string(), format!("stuck: {CONFIG_CHANGED_NOTE}")] {
            let mut run = start();
            run.git_config = Some("none".into());
            run.apply_result(&bp, ::factory::StageResult::Fail { reason: reason.clone() }, "1");
            assert!(!retry_takes_git_config(&run), "{reason}");
        }
        // Nor is a failure of the app's in those words that its own check
        // did not refuse.
        let mut run = start();
        foreman_fail(&mut run, &f.wt, CONFIG_CHANGED_NOTE, "1");
        assert!(!retry_takes_git_config(&run));
        // A run already stopped for another reason is not marked by a
        // refusal that comes back after.
        let refused = f.link().with_config(Some("sha256:recorded".into()));
        assert_eq!(refused.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        let mut stopped = start();
        stopped.stop(&bp, "1");
        assert_eq!(foreman_fail(&mut stopped, &f.wt, CONFIG_CHANGED_NOTE, "1"), Step::Park);
        assert!(!retry_takes_git_config(&stopped));
        // The app's own check refused the worktree: its Retry takes it.
        assert_eq!(refused.check(), Err(CONFIG_CHANGED_NOTE.to_string()));
        let mut run = start();
        foreman_fail(&mut run, &f.wt, CONFIG_CHANGED_NOTE, "1");
        assert!(retry_takes_git_config(&run));
        // Once: a later failure there is judged on its own.
        let mut again = start();
        foreman_fail(&mut again, &f.wt, CONFIG_CHANGED_NOTE, "1");
        assert!(!retry_takes_git_config(&again));
        for state in [
            RunState::Completed,
            RunState::Running { stage: "implement".into() },
            RunState::NeedsYou { stage: "implement".into(), question: "?".into() },
        ] {
            run.state = state.clone();
            assert!(!retry_takes_git_config(&run), "{state:?}");
        }
    }

    #[test]
    fn codex_model_and_effort_go_in_as_toml_strings() {
        // Validation keeps both to plain characters; a value that got past it
        // still stays one quoted string.
        assert_eq!(
            stage_flags(&AgentKind::Codex, Some("m\"x\\"), Some("a\nb")),
            ["-c", "model=\"m\\\"x\\\\\"", "-c", "model_reasoning_effort=\"a\\nb\""]
        );
    }

    #[test]
    fn stage_flags_per_agent() {
        let flags = |kind: &AgentKind, model, effort| stage_flags(kind, model, effort);
        assert_eq!(
            flags(&AgentKind::ClaudeCode, Some("m"), Some("high")),
            ["--model", "m", "--effort", "high"]
        );
        assert_eq!(
            flags(&AgentKind::Codex, Some("m"), Some("high")),
            ["-c", "model=\"m\"", "-c", "model_reasoning_effort=\"high\""]
        );
        assert_eq!(
            flags(&AgentKind::Pi, Some("m"), Some("high")),
            ["--model", "m", "--thinking", "high"]
        );
        assert_eq!(flags(&AgentKind::Pi, Some("m"), None), ["--model", "m"]);
        assert_eq!(
            flags(&AgentKind::Codex, None, Some("low")),
            ["-c", "model_reasoning_effort=\"low\""]
        );
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Pi] {
            assert!(flags(&kind, None, None).is_empty(), "{kind}: none set");
        }
        assert!(flags(&AgentKind::OpenCode, Some("m"), Some("high")).is_empty());
        // Antigravity: a model alone, else the effort alone.
        let agy = AgentKind::Antigravity;
        assert_eq!(flags(&agy, Some("m"), Some("high")), ["--model", "m"]);
        assert_eq!(flags(&agy, Some("m"), None), ["--model", "m"]);
        assert_eq!(flags(&agy, None, Some("high")), ["--effort", "high"]);
        assert!(flags(&agy, None, None).is_empty());
    }

    #[test]
    fn pr_outputs_record_ready_or_draft() {
        let url = "https://github.com/o/r/pull/2";
        let ready = pr_outputs(Some(url), true);
        assert_eq!(ready["pr"], serde_json::json!("ready"));
        assert_eq!(ready["pr_url"], serde_json::json!(url));
        assert_eq!(pr_outputs(Some(url), false)["pr"], serde_json::json!("draft"));
        assert!(pr_outputs(None, false).is_empty());
    }

    /// A run that has reached the foreman's handoff, its earlier stages Done
    /// with `outputs` (the last of them the stage before the handoff).
    fn run_at_handoff(stages: &[(&str, &[(&str, &str)])]) -> ::factory::Run {
        use ::factory::StageResult;
        let bp = ::factory::Blueprint::builtin();
        let (mut run, _) = ::factory::Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        for (stage, outputs) in stages {
            run.current_mut().unwrap().stage = stage.to_string();
            let outputs = outputs
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect();
            run.current_mut().unwrap().result = Some(StageResult::Done {
                next: None,
                outputs,
            });
            let mut next = run.current().unwrap().clone();
            next.result = None;
            run.attempts.push(next);
        }
        run.current_mut().unwrap().stage = "handoff".into();
        run
    }

    #[test]
    fn pr_request_uses_the_implement_outputs_as_a_draft() {
        let run = run_at_handoff(&[
            ("triage", &[("goal", "change"), ("answer", "none")]),
            (
                "implement",
                &[("pr_title", "Add CSV export"), ("pr_body", "Adds an export.")],
            ),
        ]);
        let req = pr_request(&run, "add-csv").expect("a PR request");
        assert!(req.draft);
        assert_eq!(req.base, None);
        assert_eq!(req.branch, "add-csv");
        assert_eq!(req.title, "Add CSV export");
        assert!(req.body.starts_with("Adds an export."), "{}", req.body);
        assert!(
            req.body
                .ends_with("\n\n---\nOpened as a draft by the openOrchestra factory (run r1)."),
            "{}",
            req.body
        );
    }

    #[test]
    fn answer_only_run_has_no_pr_request() {
        let run = run_at_handoff(&[("triage", &[("goal", "question"), ("answer", "Yes.")])]);
        assert!(pr_request(&run, "b").is_none());
    }

    #[test]
    fn empty_pr_title_has_no_pr_request() {
        let run = run_at_handoff(&[(
            "implement",
            &[("pr_title", "  "), ("pr_body", "Adds an export.")],
        )]);
        assert!(pr_request(&run, "b").is_none());
        let run = run_at_handoff(&[("implement", &[("pr_title", "T"), ("pr_body", "")])]);
        assert!(pr_request(&run, "b").is_none());
    }

    #[test]
    fn handoff_with_a_pr_but_no_member_fails_and_without_one_ends() {
        let pr = run_at_handoff(&[("implement", &[("pr_title", "T"), ("pr_body", "B")])]);
        assert_eq!(
            handoff_request(&pr, None).unwrap_err(),
            "the task's worktree is gone"
        );
        let answer = run_at_handoff(&[("triage", &[("answer", "Yes.")])]);
        assert_eq!(handoff_request(&answer, None), Ok(None));
    }

    #[test]
    fn the_branch_comes_from_the_member_the_run_started_on() {
        let mut t = task("t1", 2, false);
        t.members[0].branch = "first".into();
        t.members[1].branch = "second".into();
        let key = a2a_broker::task_member_pane_key("t1", &t.members[1].worktree_id);
        let m = member_for_key(&t.members, &key).unwrap();
        assert_eq!(m.branch, "second");
        assert!(member_for_key(&t.members, "task:t1:member:gone").is_none());
        let run = run_at_handoff(&[("implement", &[("pr_title", "T"), ("pr_body", "B")])]);
        let req = handoff_request(&run, Some(m)).unwrap().unwrap();
        assert_eq!(req.branch, "second");
    }

    #[test]
    fn a_retried_handoff_still_sees_the_implement_outputs() {
        use ::factory::StageResult;
        let mut run = run_at_handoff(&[("implement", &[("pr_title", "T"), ("pr_body", "B")])]);
        run.current_mut().unwrap().result = Some(StageResult::Fail {
            reason: "push failed".into(),
        });
        let mut retry = run.current().unwrap().clone();
        retry.result = None;
        run.attempts.push(retry);
        assert_eq!(pr_request(&run, "b").unwrap().title, "T");
    }

    /// A worktree whose `.harness/proof/` holds `files`.
    fn proof_worktree(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(".harness").join("proof");
        std::fs::create_dir_all(&folder).unwrap();
        for f in files {
            std::fs::write(folder.join(f), b"png").unwrap();
        }
        dir
    }

    /// A verify outcome listing `proof` as `(path, caption)`.
    fn outcome_with(proof: &[(&str, &str)]) -> ::factory::VerifyOutcome {
        ::factory::VerifyOutcome {
            ui_change: true,
            ui_reason: String::new(),
            works: ::factory::Works::Works,
            proof: proof
                .iter()
                .map(|(path, caption)| ::factory::ProofFile {
                    path: path.to_string(),
                    caption: caption.to_string(),
                })
                .collect(),
            problems: vec![],
            risk: Some(::factory::Risk::Low),
            risk_report: String::new(),
            gotchas: vec![],
        }
    }

    // Review Focus 2.
    #[test]
    fn proof_outside_the_folder_is_not_proof() {
        let wt = proof_worktree(&["a.png", "notes.txt"]);
        let dir = wt.path();
        std::fs::write(dir.join("secret.png"), b"png").unwrap();
        std::fs::create_dir(dir.join(".harness").join("proof").join("sub.png")).unwrap();
        let absolute = dir.join(".harness").join("proof").join("a.png");
        let outcome = outcome_with(&[
            (".harness/proof/a.png", "The toolbar"),
            (&absolute.to_string_lossy(), "absolute"),
            (".harness/proof/../../secret.png", "climbs out"),
            ("secret.png", "beside the folder"),
            (".harness/proof/notes.txt", "not an image"),
            (".harness/proof/missing.png", "gone"),
            (".harness/proof/sub.png", "a folder"),
            ("./.harness/proof/a.png", "again"),
            (".harness/proof/a#b.png", "a hash"),
        ]);
        let (attach, rejected) = proof_files(dir, &outcome);
        // Sent by its path from the worktree (gh's working directory), with
        // `/` on every system.
        assert_eq!(
            attach,
            vec![forge::Attachment {
                path: "./.harness/proof/a.png".into(),
                alt: "The toolbar".into(),
            }]
        );
        assert_eq!(
            rejected,
            vec![
                format!("{}: not a path in the worktree", absolute.to_string_lossy()),
                ".harness/proof/../../secret.png: outside .harness/proof/".to_string(),
                "secret.png: outside .harness/proof/".to_string(),
                ".harness/proof/notes.txt: not an image or video".to_string(),
                ".harness/proof/missing.png: missing".to_string(),
                ".harness/proof/sub.png: not a file".to_string(),
                "./.harness/proof/a.png: listed twice".to_string(),
                ".harness/proof/a#b.png: the path has a #".to_string(),
            ]
        );
        // The path sent is relative, so a `#` in the worktree's own path is
        // no matter; a name a Markdown link can't hold is left out.
        let hashed = tempfile::Builder::new().prefix("wt#").tempdir().unwrap();
        let folder = hashed.path().join(".harness").join("proof");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub").join("a.png"), b"png").unwrap();
        std::fs::write(folder.join("a b.png"), b"png").unwrap();
        let (attach, rejected) = proof_files(
            hashed.path(),
            &outcome_with(&[(".harness/proof/sub/a.png", "A"), (".harness/proof/a b.png", "B")]),
        );
        assert_eq!(attach.iter().map(|a| a.path.clone()).collect::<Vec<_>>(), vec![PathBuf::from("./.harness/proof/sub/a.png")]);
        assert_eq!(
            rejected,
            vec![".harness/proof/a b.png: the path has a character a Markdown link can't hold".to_string()]
        );
        // A video takes no alt text; the extension's case doesn't matter.
        let wt = proof_worktree(&["walk.MP4"]);
        let (attach, rejected) = proof_files(wt.path(), &outcome_with(&[(".harness/proof/walk.MP4", "Walk")]));
        assert_eq!(attach.len(), 1, "{rejected:?}");
        assert_eq!(attach[0].alt, "");
        // At most 50 go up; the rest are named.
        let names: Vec<String> = (0..51).map(|i| format!("{i}.png")).collect();
        let wt = proof_worktree(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let listed: Vec<(String, &str)> = names.iter().map(|n| (format!(".harness/proof/{n}"), "x")).collect();
        let listed: Vec<(&str, &str)> = listed.iter().map(|(p, c)| (p.as_str(), *c)).collect();
        let (attach, rejected) = proof_files(wt.path(), &outcome_with(&listed));
        assert_eq!(attach.len(), 50);
        assert_eq!(rejected, vec![".harness/proof/50.png: more than 50 proof files".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn proof_through_a_link_out_of_the_folder_is_not_proof() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("x.png"), b"png").unwrap();
        let wt = proof_worktree(&[]);
        let folder = wt.path().join(".harness").join("proof");
        std::os::unix::fs::symlink(outside.path().join("x.png"), folder.join("link.png")).unwrap();
        let (attach, rejected) = proof_files(wt.path(), &outcome_with(&[(".harness/proof/link.png", "x")]));
        assert!(attach.is_empty());
        assert_eq!(rejected, vec![".harness/proof/link.png: outside .harness/proof/".to_string()]);
        // A `.harness` that is itself a link out of the worktree.
        let wt = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outside.path().join("proof")).unwrap();
        std::fs::write(outside.path().join("proof").join("y.png"), b"png").unwrap();
        std::os::unix::fs::symlink(outside.path(), wt.path().join(".harness")).unwrap();
        let (attach, rejected) = proof_files(wt.path(), &outcome_with(&[(".harness/proof/y.png", "y")]));
        assert!(attach.is_empty());
        assert_eq!(rejected, vec![".harness/proof/y.png: outside .harness/proof/".to_string()]);
    }

    /// A run at its handoff that implemented and then verified with
    /// `verify`'s outputs.
    fn verified_run(verify: &[(&str, &str)]) -> Run {
        run_at_handoff(&[IMPLEMENTED, ("verify", verify)])
    }

    #[test]
    fn pr_body_has_proof_and_merge_risk_sections() {
        let wt = proof_worktree(&["a.png"]);
        let run = verified_run(&[
            ("ui_change", "yes: the button moved"),
            ("works", "works"),
            (
                "proof",
                r#"[{"path": ".harness/proof/a.png", "caption": "The new\nbutton"},
                    {"path": ".harness/proof/log.txt", "caption": "A log"}]"#,
            ),
            ("risk", "low"),
            ("risk_report", "Low: one file, covered by tests.\n"),
        ]);
        let bp = Blueprint::builtin();
        let proof = PrProof::of(&run, &bp, wt.path()).expect("the run verified");
        let req = pr_request_with(&run, "b", Some(&proof)).unwrap();
        assert_eq!(
            req.body,
            "B\n\n## Proof\n\n- The new button\n  ![The new button](./proof/a.png)\n\
             - Not attached: .harness/proof/log.txt: not an image or video\n\n\
             ## Merge risk\n\nLow: one file, covered by tests.\n\n\
             ---\nOpened as a draft by the openOrchestra factory (run r1)."
        );
        assert_eq!(
            req.attach,
            vec![forge::Attachment {
                path: "./.harness/proof/a.png".into(),
                alt: "The new button".into(),
            }]
        );
        // The reference names the attached file from the body file's
        // folder, `.harness/`, the way gh reads a body file's paths.
        assert_eq!(Path::new(PR_BODY_FILE).parent(), Some(Path::new(".harness")));
        let reference = body_ref(&req.attach[0].path);
        assert_eq!(reference, "./proof/a.png");
        assert!(req.body.contains(&format!("]({reference})")));
        assert!(wt.path().join(".harness").join(&reference).is_file());
        // A UI change with nothing to attach says so.
        let unproven = verified_run(&[("ui_change", "yes"), ("works", "works"), ("risk_report", "Low.")]);
        let proof = PrProof::of(&unproven, &bp, wt.path()).unwrap();
        assert!(
            pr_request_with(&unproven, "b", Some(&proof))
                .unwrap()
                .body
                .contains("## Proof\n\nNo proof of the UI change.\n\n## Merge risk\n\nLow."),
        );
        // The plain request is today's: no sections, nothing attached.
        let plain = pr_request(&run, "b").unwrap();
        assert!(!plain.body.contains("## Proof") && plain.attach.is_empty(), "{}", plain.body);
        // A workflow with no verify stage, or a verify that never finished:
        // no proof at all.
        let mut no_verify = bp.clone();
        for stage in no_verify.stages.values_mut() {
            stage.verifies = false;
        }
        assert_eq!(PrProof::of(&run, &no_verify, wt.path()), None);
        let mut unfinished = run.clone();
        let verify = unfinished.attempts.iter_mut().find(|a| a.stage == "verify").unwrap();
        verify.result = Some(::factory::StageResult::Fail { reason: "x".into() });
        assert_eq!(PrProof::of(&unfinished, &bp, wt.path()), None);
        assert_eq!(PrProof::of(&run_at_handoff(&[IMPLEMENTED]), &bp, wt.path()), None);
    }

    #[test]
    fn long_captions_and_risk_reports_are_capped() {
        assert_eq!(capped("abc", 3), "abc");
        assert_eq!(capped("abcd", 3), "abc…");
        // Cut at a character, never inside one.
        assert_eq!(capped("ééé", 2), "éé…");
        let wt = proof_worktree(&["a.png"]);
        let long = "é".repeat(400);
        let mut outcome = outcome_with(&[(".harness/proof/a.png", &long)]);
        outcome.risk_report = "r".repeat(9000);
        let (items, rejected) = checked_proof(wt.path(), &outcome);
        assert!(rejected.is_empty(), "{rejected:?}");
        let caption = format!("{}…", "é".repeat(300));
        assert_eq!(items[0].caption, caption);
        assert_eq!(items[0].file.alt, caption);
        let proof = PrProof { outcome, items, rejected };
        let sections = proof.sections();
        assert!(sections.ends_with(&format!("## Merge risk\n\n{}…", "r".repeat(8000))), "{}", sections.len());
    }

    #[test]
    fn an_inline_alt_escapes_what_ends_it() {
        let wt = proof_worktree(&["a.png"]);
        let outcome = outcome_with(&[(".harness/proof/a.png", r"a\b [c]")]);
        let (items, rejected) = checked_proof(wt.path(), &outcome);
        let proof = PrProof { outcome, items, rejected };
        assert!(
            proof
                .sections()
                .contains(concat!(r"- a\b [c]", "\n", r"  ![a\\b \[c\]](./proof/a.png)")),
            "{}",
            proof.sections()
        );
    }

    #[test]
    fn no_ui_change_body() {
        let wt = proof_worktree(&[]);
        let run = verified_run(&[
            ("ui_change", "no: only the CSV writer changed"),
            ("works", "works"),
            ("risk", "low"),
            ("risk_report", "Low."),
        ]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        let req = pr_request_with(&run, "b", Some(&proof)).unwrap();
        assert!(
            req.body.starts_with(
                "B\n\n## Proof\n\nNo UI change: only the CSV writer changed\n\n## Merge risk\n\nLow.\n\n---\n"
            ),
            "{}",
            req.body
        );
        assert!(req.attach.is_empty());
    }

    #[test]
    fn a_broken_change_says_so_in_the_pr_body() {
        let wt = proof_worktree(&["a.png"]);
        let run = verified_run(&[
            ("ui_change", "yes: the export button"),
            ("works", "broken"),
            (
                "problems",
                r#"[{"problem": "The button does\nnothing", "fix": "Wire its click handler"},
                    {"problem": "The label is cut off"}]"#,
            ),
            ("proof", r#"[{"path": ".harness/proof/a.png", "caption": "Clicked, nothing"}]"#),
            ("risk", "medium"),
            ("risk_report", "Medium."),
        ]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        assert_eq!(proof.outcome.problems.len(), 2, "{:?}", proof.outcome.problems);
        let body = pr_request_with(&run, "b", Some(&proof)).unwrap().body;
        assert!(
            body.contains(
                "## Proof\n\nVerify found the change broken:\n\
                 - The button does nothing (fix: Wire its click handler)\n\
                 - The label is cut off\n\
                 - Clicked, nothing\n  ![Clicked, nothing](./proof/a.png)\n\n## Merge risk"
            ),
            "{body}"
        );
        // Broken with no problem listed still says it.
        let run = verified_run(&[("ui_change", "yes"), ("works", "broken"), ("risk_report", "R.")]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        assert!(
            proof.sections().starts_with("## Proof\n\nVerify found the change broken.\nNo proof of the UI change.\n"),
            "{}",
            proof.sections()
        );
    }

    #[test]
    fn an_app_that_could_not_run_says_so_in_the_pr_body() {
        let wt = proof_worktree(&[]);
        let run = verified_run(&[
            ("ui_change", "yes: the settings page"),
            ("works", "could_not_run"),
            ("risk", "low"),
            ("risk_report", "Low."),
        ]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        assert_eq!(
            proof.sections(),
            "## Proof\n\nVerify could not run the app: the settings page\n\n## Merge risk\n\nLow."
        );
        // With no reason given.
        let run = verified_run(&[("ui_change", "yes"), ("works", "could_not_run"), ("risk_report", "Low.")]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        assert!(proof.sections().starts_with("## Proof\n\nVerify could not run the app.\n\n"), "{}", proof.sections());
        // No UI change: what verify could run doesn't change the line.
        let run = verified_run(&[("ui_change", "no: docs"), ("works", "could_not_run"), ("risk_report", "Low.")]);
        let proof = PrProof::of(&run, &Blueprint::builtin(), wt.path()).unwrap();
        assert!(proof.sections().starts_with("## Proof\n\nNo UI change: docs\n\n"), "{}", proof.sections());
    }

    /// The plan the PR job gets for `run`, verified in `wt`.
    fn plan_of(run: &Run, wt: &Path) -> PrPlan {
        let proof = PrProof::of(run, &Blueprint::builtin(), wt);
        pr_plan(proof, |p| Ok(pr_request_with(run, "add-csv", p))).unwrap().unwrap()
    }

    const PROVEN: &[(&str, &str)] = &[
        ("ui_change", "yes"),
        ("works", "works"),
        ("proof", r#"[{"path": ".harness/proof/a.png", "caption": "The button"}]"#),
        ("risk", "low"),
        ("risk_report", "Low."),
    ];

    #[test]
    fn edit_replaces_proof_on_an_open_pr() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png"]);
        let plan = plan_of(&verified_run(PROVEN), wt.path());
        let unused = || Err(forge::ForgeError::Unavailable);
        // Re-verify or Retry: the PR is open, and its body is this run's
        // (as GitHub returns it, with CRLF), so its body and proof are
        // replaced; nothing is created.
        let ours = "Old body.\r\n\r\n---\r\nOpened as a draft by the openOrchestra factory (run r1).";
        let forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], unused()).with_bodies(vec![Ok(ours.into())]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert_eq!(forge.creates(), 0);
        assert_eq!(*forge.body_reads.lock().unwrap(), vec!["https://github.com/o/r/pull/7".to_string()]);
        assert_eq!(
            *forge.edits.lock().unwrap(),
            vec![(
                "https://github.com/o/r/pull/7".to_string(),
                Some(plan.req.body.clone()),
                plan.req.attach.clone()
            )]
        );
        assert_eq!(
            done,
            Delivered {
                url: "https://github.com/o/r/pull/7".into(),
                proof: Some(ProofReport { attached: 1, not_attached: vec![], cant_attach: false, edit_failed: None, kept: None }),
            }
        );
        let outputs = delivered_outputs(&done);
        assert_eq!(outputs["attached"], serde_json::json!(1));
        assert_eq!(outputs["not_attached"], serde_json::json!([]));
        assert!(!outputs.contains_key("note"));
        // A run that did not verify leaves an open PR as it is.
        let plain = forge::CreatePrRequest { attach: vec![], ..plan.req.clone() };
        let forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], unused());
        let done = deliver_pr(&forge, wt.path(), &plain, None, &()).unwrap();
        assert!(forge.edits.lock().unwrap().is_empty());
        assert_eq!(done.proof, None);
        assert_eq!(delivered_outputs(&done), pr_outputs(Some("https://github.com/o/r/pull/7"), false));
    }

    #[test]
    fn a_pr_opened_by_hand_keeps_its_description() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png"]);
        let plan = plan_of(&verified_run(PROVEN), wt.path());
        let unused = || Err(forge::ForgeError::Unavailable);
        let url = "https://github.com/o/r/pull/7".to_string();
        // An earlier factory run's PR (another run id in its footer) is
        // factory-written too: its body is replaced (R27).
        let earlier = "Old proof.\r\n\r\n---\r\nOpened as a draft by the openOrchestra factory (run r12).";
        let forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], unused()).with_bodies(vec![Ok(earlier.into())]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert_eq!(
            *forge.edits.lock().unwrap(),
            vec![(url.clone(), Some(plan.req.body.clone()), plan.req.attach.clone())]
        );
        assert_eq!(done.proof.unwrap().kept, None);
        // No factory footer (the owner's own words), or a body that could
        // not be read: the proof is appended, the body left as it is.
        for body in [Ok("My own words.".to_string()), Err(forge::ForgeError::CommandFailed { message: "HTTP 502".into() })] {
            let forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], unused()).with_bodies(vec![body]);
            let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
            assert_eq!(forge.creates(), 0);
            assert_eq!(*forge.edits.lock().unwrap(), vec![(url.clone(), None, plan.req.attach.clone())]);
            let report = done.proof.clone().unwrap();
            assert_eq!((report.attached, report.kept), (1, Some(KEPT_THEIR_BODY)));
            assert_eq!(
                delivered_outputs(&done)["note"],
                serde_json::json!("added proof to a PR you opened; its description was left as you wrote it")
            );
        }
        // Nothing to attach: the PR is not touched at all.
        let run = verified_run(&[("ui_change", "no: docs"), ("works", "works"), ("risk", "low"), ("risk_report", "Low.")]);
        let plan = plan_of(&run, wt.path());
        let forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], unused()).with_bodies(vec![Ok("Mine.".into())]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert!(forge.edits.lock().unwrap().is_empty());
        assert_eq!(done.proof.unwrap().kept, Some(FOUND_THEIR_PR));
        // The mark the check looks for starts the footer the body ends with.
        assert!(plan.req.body.ends_with(&format!("\n---\n{}.", factory_footer("r1"))));
        assert!(factory_footer("r1").starts_with(FACTORY_FOOTER_MARK));
    }

    #[test]
    fn a_partial_upload_takes_the_failed_files_out_of_the_body() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png", "b.png"]);
        let run = verified_run(&[
            ("ui_change", "yes"),
            ("works", "works"),
            (
                "proof",
                r#"[{"path": ".harness/proof/a.png", "caption": "A"},
                    {"path": ".harness/proof/b.png", "caption": "B"}]"#,
            ),
            ("risk", "low"),
            ("risk_report", "Low."),
        ]);
        let plan = plan_of(&run, wt.path());
        assert!(plan.req.body.contains("- A\n  ![A](./proof/a.png)\n- B\n  ![B](./proof/b.png)\n\n## Merge risk"), "{}", plan.req.body);
        // gh made the PR, rewrote a.png's reference to its upload, and
        // left b.png's, which failed.
        let live = plan.req.body.replace("./proof/a.png", "https://github.com/user-attachments/assets/1");
        let b = PathBuf::from("./.harness/proof/b.png");
        let partial = forge::PrInfo { attach_failed: vec![b.clone()], ..pr(8, PrState::Draft) };
        let forge = StubForge::new(vec![Ok(None)], Ok(partial.clone())).with_bodies(vec![Ok(live.clone())]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        let fixed = live.replace(
            "- B\n  ![B](./proof/b.png)\n\n## Merge risk",
            "- Not attached: .harness/proof/b.png: the upload failed\n\n## Merge risk",
        );
        assert_ne!(fixed, live);
        // The body is read back and edited once, with nothing attached.
        assert_eq!(*forge.body_reads.lock().unwrap(), vec!["https://github.com/o/r/pull/8".to_string()]);
        assert_eq!(*forge.edits.lock().unwrap(), vec![("https://github.com/o/r/pull/8".to_string(), Some(fixed), vec![])]);
        let report = done.proof.unwrap();
        assert_eq!((report.attached, report.edit_failed), (1, None));
        assert_eq!(report.not_attached, vec![".harness/proof/b.png".to_string()]);
        // The read fails: the PR is kept, and the note says the body is stale.
        let forge = StubForge::new(vec![Ok(None)], Ok(partial.clone()))
            .with_bodies(vec![Err(forge::ForgeError::CommandFailed { message: "HTTP 502".into() })]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert!(forge.edits.lock().unwrap().is_empty());
        assert_eq!(
            done.proof.unwrap().edit_failed.as_deref(),
            Some("couldn't take the failed uploads out of the PR's description (HTTP 502)")
        );
        // Nothing uploaded: the run is held anyway, and the body left.
        let none = forge::PrInfo { attach_failed: vec![PathBuf::from("./.harness/proof/a.png"), b], ..pr(8, PrState::Draft) };
        let forge = StubForge::new(vec![Ok(None)], Ok(none));
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert!(forge.body_reads.lock().unwrap().is_empty());
        assert_eq!(done.proof.unwrap().attached, 0);
    }

    #[test]
    fn without_failed_uploads_keeps_the_rest_of_the_body() {
        let wt = proof_worktree(&["a.png", "b.png"]);
        let mut outcome = outcome_with(&[(".harness/proof/a.png", "A"), (".harness/proof/b.png", "B")]);
        outcome.risk_report = "Low.".into();
        let (items, rejected) = checked_proof(wt.path(), &outcome);
        let failed = [&items[0]];
        // GitHub's CRLF, a file already not attached, and a footer.
        let body = "Text.\r\n\r\n## Proof\r\n\r\n- A\r\n  ![A](./proof/a.png)\r\n- B\r\n  ![B](https://u/2)\r\n\
                    - Not attached: x.txt: not an image or video\r\n\r\n## Merge risk\r\n\r\nLow.\r\n\r\n---\r\nfooter";
        assert_eq!(
            without_failed_uploads(body, &failed, "the upload failed"),
            "Text.\n\n## Proof\n\n- B\n  ![B](https://u/2)\n- Not attached: x.txt: not an image or video\n\
             - Not attached: .harness/proof/a.png: the upload failed\n\n## Merge risk\n\nLow.\n\n---\nfooter"
        );
        // A reference already gone (edited by hand): the body is as it was.
        let gone = "## Proof\n\n- B\n  ![B](https://u/2)\n\n## Merge risk\n";
        assert_eq!(without_failed_uploads(gone, &failed, "x"), gone);
        assert!(rejected.is_empty());
    }

    #[test]
    fn a_failed_proof_edit_keeps_the_stage_and_attaches_nothing() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png"]);
        let run = verified_run(&[
            ("ui_change", "yes"),
            ("works", "works"),
            (
                "proof",
                r#"[{"path": ".harness/proof/a.png", "caption": "A"},
                    {"path": ".harness/proof/x.txt", "caption": "X"}]"#,
            ),
        ]);
        let plan = plan_of(&run, wt.path());
        let mut forge = StubForge::new(vec![Ok(Some(pr(7, PrState::Draft)))], Err(forge::ForgeError::Unavailable));
        forge.edit_error = Some(forge::ForgeError::CommandFailed { message: "HTTP 502".into() });
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert_eq!(done.url, "https://github.com/o/r/pull/7");
        assert_eq!(forge.creates(), 0);
        let report = done.proof.clone().unwrap();
        assert_eq!(report.attached, 0);
        assert_eq!(report.not_attached, vec![".harness/proof/x.txt".to_string(), ".harness/proof/a.png".to_string()]);
        let outputs = delivered_outputs(&done);
        assert_eq!(outputs["attached"], serde_json::json!(0));
        assert_eq!(outputs["note"], serde_json::json!("couldn't update the PR's proof (HTTP 502)"));
        assert_eq!(outputs["pr_url"], serde_json::json!("https://github.com/o/r/pull/7"));
    }

    #[test]
    fn a_failed_upload_counts_as_not_attached() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png", "b.png"]);
        let run = verified_run(&[
            ("ui_change", "yes"),
            ("works", "works"),
            (
                "proof",
                r#"[{"path": ".harness/proof/a.png", "caption": "A"},
                    {"path": ".harness/proof/b.png", "caption": "B"}]"#,
            ),
        ]);
        let plan = plan_of(&run, wt.path());
        let b = PathBuf::from("./.harness/proof/b.png");
        let partial = forge::PrInfo { attach_failed: vec![b], ..pr(8, PrState::Draft) };
        // (Its body, read back, no longer references the failed file.)
        let forge = StubForge::new(vec![Ok(None)], Ok(partial)).with_bodies(vec![Ok("Edited.".into())]);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert_eq!(done.url, "https://github.com/o/r/pull/8");
        assert_eq!(
            done.proof,
            Some(ProofReport {
                attached: 1,
                not_attached: vec![".harness/proof/b.png".into()],
                cant_attach: false,
                edit_failed: None,
                kept: None,
            })
        );
        // The create failed but the PR turned up: none of it is known to
        // have reached it.
        let failed = Err(forge::ForgeError::CommandFailed { message: "killed".into() });
        let forge = StubForge::new(vec![Ok(None), Ok(Some(pr(9, PrState::Draft)))], failed);
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        assert_eq!(done.proof.unwrap().attached, 0);
    }

    #[test]
    fn an_old_gh_attaches_nothing_and_says_so() {
        use forge::PrState;
        let wt = proof_worktree(&["a.png"]);
        let plan = plan_of(&verified_run(PROVEN), wt.path());
        let mut forge = StubForge::new(vec![Ok(None)], Ok(pr(8, PrState::Draft)));
        forge.attach = false;
        let done = deliver_pr(&forge, wt.path(), &plan.req, plan.proof.as_ref(), &()).unwrap();
        let sent = forge.created.lock().unwrap().clone().unwrap();
        assert!(sent.attach.is_empty());
        assert!(
            sent.body.contains(
                "## Proof\n\nNo proof of the UI change.\n\
                 - Not attached: .harness/proof/a.png: the GitHub CLI here can't attach proof; update gh\n\n## Merge risk"
            ),
            "{}",
            sent.body
        );
        assert!(!sent.body.contains("- The button"), "{}", sent.body);
        assert_eq!(
            done.proof,
            Some(ProofReport {
                attached: 0,
                not_attached: vec![".harness/proof/a.png".into()],
                cant_attach: true,
                edit_failed: None,
                kept: None,
            })
        );
        let outputs = delivered_outputs(&done);
        assert_eq!(outputs["attached"], serde_json::json!(0));
        assert_eq!(outputs["not_attached"], serde_json::json!([".harness/proof/a.png"]));
        assert_eq!(outputs["note"], serde_json::json!(CANT_ATTACH));
    }

    const IMPLEMENTED: (&str, &[(&str, &str)]) =
        ("implement", &[("pr_title", "T"), ("pr_body", "B")]);
    const PR_URL: &str = "https://github.com/o/r/pull/7";
    /// A verify that found no UI change, at low risk: the hold rule lets
    /// the PR on to the CI checks.
    const NO_UI_VERIFY: (&str, &[(&str, &str)]) = (
        "verify",
        &[("ui_change", "no: docs only"), ("works", "works"), ("risk", "low")],
    );

    #[test]
    fn foreman_jobs_dispatch_by_does() {
        use ::factory::ForemanJob;
        let bp = ready_pr();
        assert_eq!(foreman_job(&bp, "create_pr"), ForemanJob::OpenPr);
        assert_eq!(foreman_job(&bp, "monitor_ci"), ForemanJob::WatchCi);
        assert_eq!(foreman_job(&bp, "handoff"), ForemanJob::Deliver);
        // Request to PR's handoff, and anything unknown, delivers.
        assert_eq!(foreman_job(&Blueprint::builtin(), "handoff"), ForemanJob::Deliver);
        assert_eq!(foreman_job(&bp, "gone"), ForemanJob::Deliver);
    }

    #[test]
    fn deliver_without_an_open_pr_pushes_and_opens_a_draft() {
        // Request to PR: implement, then the handoff opens the draft.
        let run = run_at_handoff(&[IMPLEMENTED]);
        assert_eq!(deliver_plan(&run, &Blueprint::builtin(), Some("abc"), None, Some(false)), DeliverPlan::OpenDraft);
        // An open_pr that failed left no PR behind.
        let run = run_at_handoff(&[IMPLEMENTED, ("create_pr", &[])]);
        assert_eq!(deliver_plan(&run, &ready_pr(), Some("abc"), None, Some(false)), DeliverPlan::OpenDraft);
        // An answer-only run opens nothing.
        let run = run_at_handoff(&[("triage", &[("goal", "question"), ("answer", "Yes.")])]);
        assert_eq!(deliver_plan(&run, &ready_pr(), Some("abc"), None, Some(false)), DeliverPlan::NoPr);
    }

    #[test]
    fn deliver_marks_ready_only_after_green() {
        let bp = ready_pr();
        let run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("self_review", &[("verdict", "pass")]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "red"), ("commit", "old")]),
            ("ci_fixes", &[("summary", "fixed")]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), None, Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
        // No watch at all (a hand-written workflow): left a draft.
        let run = run_at_handoff(&[IMPLEMENTED, NO_UI_VERIFY, ("create_pr", &[("pr_url", PR_URL)])]);
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_A_DRAFT,
            }
        );
    }

    #[test]
    fn deliver_leaves_a_draft_when_the_review_did_not_pass() {
        let bp = ready_pr();
        let run_with = |verdict| {
            run_at_handoff(&[
                IMPLEMENTED,
                NO_UI_VERIFY,
                ("self_review", &[("verdict", "fixes")]),
                ("code_review_fixes", &[("summary", "fixed")]),
                ("self_review", &[("verdict", verdict)]),
                ("create_pr", &[("pr_url", PR_URL)]),
                ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
            ])
        };
        // An agent that routed on past a failed review: CI green, still a draft.
        assert_eq!(
            deliver_plan(&run_with("fixes"), &bp, Some("abc"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: "left the PR as a draft: the review did not pass",
            }
        );
        // The latest review is the one that counts, read loosely.
        assert_eq!(
            deliver_plan(&run_with(" Pass\n"), &bp, Some("abc"), None, Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
        // Any stage that gave a verdict is a review.
        let run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("code_review", &[("verdict", "fixes")]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_REVIEW_FAILED,
            }
        );
    }

    #[test]
    fn deliver_leaves_a_draft_after_new_commits() {
        let run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        let left = |note| DeliverPlan::LeaveDraft {
            url: PR_URL.into(),
            note,
        };
        // A commit made after the green watch: CI never ran on it.
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("def"), None, Some(false)),
            left("left the PR as a draft: new commits since CI passed")
        );
        // The branch's commit could not be read: not marked ready either.
        assert_eq!(deliver_plan(&run, &ready_pr(), None, None, Some(false)), left(LEFT_UNREAD_HEAD));
        // A green watch that recorded no commit proves nothing.
        let run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green")]),
        ]);
        assert_eq!(deliver_plan(&run, &ready_pr(), Some("abc"), None, Some(false)), left(LEFT_NEW_COMMITS));
    }

    #[test]
    fn deliver_leaves_a_draft_after_red() {
        let run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
            ("ci_fixes", &[("summary", "more")]),
            ("monitor_ci", &[("outcome", "red"), ("commit", "def")]),
        ]);
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("def"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_A_DRAFT,
            }
        );
    }

    /// A UI change verified with proof at low risk, unless `verify` says
    /// otherwise.
    const UI_VERIFY: &[(&str, &str)] = &[
        ("ui_change", "yes: the export button moved"),
        ("works", "works"),
        ("proof", r#"[{"path": ".harness/proof/a.png", "caption": "The button"}]"#),
        ("risk", "low"),
        ("risk_report", "Low."),
    ];

    /// A Request to Ready PR run at its handoff: reviewed, verified with
    /// `verify` on change `verified`, its PR opened with `attached` proof
    /// files, and CI green on commit `abc`.
    fn verified_at_handoff(verify: &[(&str, &str)], verified: Option<&str>, attached: &str) -> Run {
        let mut run = run_at_handoff(&[
            IMPLEMENTED,
            ("self_review", &[("verdict", "pass")]),
            ("verify", verify),
            ("sync_base", &[("outcome", "synced")]),
            ("create_pr", &[("pr_url", PR_URL), ("attached", attached)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        run.attempts[2].verified_change = verified.map(String::from);
        run.state = RunState::Running {
            stage: "handoff".into(),
        };
        run
    }

    /// `verify`'s outputs with `key` set to `value` (or left out, `None`).
    fn with(verify: &[(&'static str, &'static str)], key: &'static str, value: Option<&'static str>) -> Vec<(&'static str, &'static str)> {
        let mut out: Vec<_> = verify.iter().copied().filter(|(k, _)| *k != key).collect();
        out.extend(value.map(|v| (key, v)));
        out
    }

    fn held(reason: &'static str) -> DeliverPlan {
        DeliverPlan::Hold {
            url: PR_URL.into(),
            reason,
        }
    }

    #[test]
    fn a_branch_that_changes_ci_workflows_is_held_not_marked_ready() {
        let run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        let bp = ready_pr();
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(true)),
            held("Changes CI workflows")
        );
        // Its files could not be read: never ready on a guess.
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), None),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_UNREAD_FILES,
            }
        );
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
    }

    #[test]
    fn a_verified_ui_change_with_proof_goes_ready() {
        let run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("abc"), Some("c1"), Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
        // A medium risk is fine too.
        let run = verified_at_handoff(&with(UI_VERIFY, "risk", Some("Medium")), Some("c1"), "1");
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("abc"), Some("c1"), Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
    }

    #[test]
    fn a_clean_rebase_keeps_the_verification() {
        let dir = temp_repo();
        let repo = dir.path();
        let lines = |edit: &str, first: &str| {
            let mut l: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
            l[14] = edit.to_string();
            l.insert(0, first.to_string());
            l.join("\n") + "\n"
        };
        commit_file(repo, "f.txt", &lines("line 15", "top"), "base file");
        git_in(repo, &["switch", "-qc", "feat"]);
        commit_file(repo, "f.txt", &lines("line 15 changed", "top"), "the change");
        let verified = change_id(&NoPromptRunner, repo, "main").unwrap();
        // The base moves, in the same file above the edit (its line
        // numbers shift), and the branch is rebased cleanly onto it.
        git_in(repo, &["switch", "-q", "main"]);
        let mut moved = lines("line 15", "top").replace("top\n", "top\nnew one\nnew two\n");
        moved = moved.replace("line 1\n", "line 1 edited\n");
        commit_file(repo, "f.txt", &moved, "base moved");
        git_in(repo, &["switch", "-q", "feat"]);
        git_in(repo, &["rebase", "-q", "main"]);
        let rebased = change_id(&NoPromptRunner, repo, "main").unwrap();
        assert_eq!(rebased, verified);
        // The run is not verified again: its PR goes ready.
        let run = verified_at_handoff(UI_VERIFY, Some(&verified), "1");
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("abc"), Some(&rebased), Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
        // A commit that changes what the branch does is a new change.
        // (Whatever line endings the checkout has: `line 3` is unique.)
        let text = std::fs::read_to_string(repo.join("f.txt")).unwrap();
        assert!(text.contains("line 3"));
        commit_file(repo, "f.txt", &text.replace("line 3", "line 3 fixed"), "a CI fix");
        let fixed = change_id(&NoPromptRunner, repo, "main").unwrap();
        assert_ne!(fixed, verified);
        assert_eq!(deliver_plan(&run, &ready_pr(), Some("abc"), Some(&fixed), Some(false)), DeliverPlan::Reverify);
        // A base that is not there: no id, which counts as changed.
        assert!(change_id(&NoPromptRunner, repo, "origin/nowhere").is_err());
        // An option-shaped base never reaches git.
        let refused = change_id(&NoPromptRunner, repo, "--output=/tmp/x").unwrap_err();
        assert!(refused.contains("refusing"), "{refused}");
    }

    #[test]
    fn a_changed_binary_file_is_a_new_change() {
        let dir = temp_repo();
        let repo = dir.path();
        git_in(repo, &["switch", "-qc", "feat"]);
        std::fs::write(repo.join("logo.png"), [0u8, 1, 2, 3, 255, 0, 9]).unwrap();
        git_in(repo, &["add", "logo.png"]);
        git_in(repo, &["commit", "-qm", "logo"]);
        let first = change_id(&NoPromptRunner, repo, "main").unwrap();
        std::fs::write(repo.join("logo.png"), [0u8, 1, 2, 3, 255, 0, 8]).unwrap();
        git_in(repo, &["commit", "-qam", "logo again"]);
        assert_ne!(change_id(&NoPromptRunner, repo, "main").unwrap(), first);
    }

    #[test]
    fn a_ci_fix_after_verify_reverifies() {
        let bp = ready_pr();
        let mut run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        // ci_fixes committed since verify: the change is not the one seen.
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)), DeliverPlan::Reverify);
        // A change that could not be read, or never recorded, counts as
        // changed too.
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), DeliverPlan::Reverify);
        let unrecorded = verified_at_handoff(UI_VERIFY, None, "1");
        assert_eq!(deliver_plan(&unrecorded, &bp, Some("abc"), Some("c1"), Some(false)), DeliverPlan::Reverify);
        // The handoff ends routed to verify, and verify runs again.
        let before = run.attempts.len();
        let step = reverify_or_hold(&mut run, &bp, "9").unwrap();
        assert!(matches!(step, Step::Start { ref stage, attempt: 2 } if stage == "verify"), "{step:?}");
        assert_eq!(run.attempts.len(), before + 1);
        assert!(matches!(
            &run.attempts[before - 1].result,
            Some(::factory::StageResult::Done { next: Some(n), .. }) if n == "verify"
        ));
        assert_eq!(run.held, None);
        // No UI change: what landed since doesn't matter.
        let run = verified_at_handoff(&with(UI_VERIFY, "ui_change", Some("no: docs")), Some("c1"), "0");
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
    }

    #[test]
    fn reverify_at_the_cap_holds_changed_after_verification() {
        let bp = ready_pr();
        let mut run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        // Verify has had its three rounds.
        for n in 2..=3 {
            let mut again = run.attempts[2].clone();
            again.attempt = n;
            run.attempts.insert(2, again);
        }
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)), DeliverPlan::Reverify);
        let before = run.attempts.len();
        assert_eq!(reverify_or_hold(&mut run, &bp, "9"), Err(::factory::HOLD_CHANGED));
        assert_eq!(run.attempts.len(), before, "nothing changed");
        // The hold keeps the PR the handoff left a draft.
        assert_eq!(hold_at_handoff(&mut run, PR_URL, ::factory::HOLD_CHANGED, "9"), Step::Finish);
        assert_eq!(run.state, RunState::Completed);
        assert_eq!(run.held.as_deref(), Some("Changed after verification"));
        match &run.current().unwrap().result {
            Some(::factory::StageResult::Done { next, outputs }) => {
                assert_eq!(next.as_deref(), Some(::factory::END));
                assert_eq!(outputs["pr_url"], serde_json::json!(PR_URL));
                assert_eq!(outputs["pr"], serde_json::json!("draft"));
                assert_eq!(outputs["note"], serde_json::json!("Changed after verification"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(super::factory_board::pr_url(Some(&bp), &run).as_deref(), Some(PR_URL));
        // A run no longer running is not held.
        let mut stopped = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        stopped.state = RunState::Failed {
            stage: "handoff".into(),
            reason: "stopped".into(),
        };
        assert_eq!(hold_at_handoff(&mut stopped, PR_URL, ::factory::HOLD_CHANGED, "9"), Step::Park);
        assert_eq!(stopped.held, None);
        assert!(stopped.current().unwrap().result.is_none());
    }

    #[test]
    fn high_risk_holds() {
        let bp = ready_pr();
        let run = verified_at_handoff(&with(UI_VERIFY, "risk", Some("high")), Some("c1"), "1");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("Merge risk high"));
        // An unknown or missing risk counts as high (R5).
        for risk in [Some("unsure"), None] {
            let run = verified_at_handoff(&with(UI_VERIFY, "risk", risk), Some("c1"), "1");
            assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("Merge risk high"));
        }
        // With no UI change as well.
        let no_ui = with(&with(UI_VERIFY, "risk", Some("high")), "ui_change", Some("no: config"));
        let run = verified_at_handoff(&no_ui, None, "0");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), held("Merge risk high"));
    }

    #[test]
    fn could_not_run_holds_a_ui_change() {
        let bp = ready_pr();
        let run = verified_at_handoff(&with(UI_VERIFY, "works", Some("could_not_run")), Some("c1"), "1");
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)),
            held("The app could not run for verification")
        );
        // A change with no UI needs no running app.
        let no_ui = with(&with(UI_VERIFY, "works", Some("could_not_run")), "ui_change", Some("no: a script"));
        let run = verified_at_handoff(&no_ui, None, "0");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), DeliverPlan::MarkReady(PR_URL.into()));
        // A broken app an agent routed past is not held, nor ready.
        let run = verified_at_handoff(&with(UI_VERIFY, "works", Some("broken")), Some("c1"), "1");
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_BROKEN,
            }
        );
    }

    #[test]
    fn no_proof_holds_a_ui_change() {
        let bp = ready_pr();
        let run = verified_at_handoff(&with(UI_VERIFY, "proof", Some("[]")), Some("c1"), "0");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("No proof of the UI change"));
        let run = verified_at_handoff(&with(UI_VERIFY, "proof", None), Some("c1"), "0");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("No proof of the UI change"));
    }

    #[test]
    fn unattached_proof_holds() {
        let bp = ready_pr();
        let run = verified_at_handoff(UI_VERIFY, Some("c1"), "0");
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("Proof could not be attached"));
        // A PR stage that recorded no count attached nothing.
        let mut run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        if let Some(::factory::StageResult::Done { outputs, .. }) = &mut run.attempts[4].result {
            outputs.remove("attached");
        }
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("Proof could not be attached"));
        // The count as a number, as the app writes it.
        if let Some(::factory::StageResult::Done { outputs, .. }) = &mut run.attempts[4].result {
            outputs.insert("attached".into(), serde_json::json!(2));
        }
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), DeliverPlan::MarkReady(PR_URL.into()));
    }

    #[test]
    fn no_ui_change_goes_ready_without_proof() {
        let no_ui = [("ui_change", "no: only the CLI's help text"), ("works", "works"), ("proof", "[]"), ("risk", "low")];
        let run = verified_at_handoff(&no_ui, None, "0");
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("abc"), None, Some(false)),
            DeliverPlan::MarkReady(PR_URL.into())
        );
        // The CI checks come first: a head CI did not pass on is left a draft.
        assert_eq!(
            deliver_plan(&run, &ready_pr(), Some("def"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: LEFT_NEW_COMMITS,
            }
        );
    }

    #[test]
    fn a_held_run_is_not_loaded_while_another_run_of_its_task_is_active() {
        let bp = ready_pr();
        let held_run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        let (mut other, _) = Run::start("r2", "t1", "Something else", &bp, BTreeMap::new(), "5");
        // Another run of the task is running: the held run waits, and the
        // action says why.
        assert!(other_chain_active([&other], "t1", chain_root(&held_run)));
        assert_eq!(ANOTHER_RUN_ACTIVE_NOTE, "another run of this task is active; try again once it stops");
        // Not once it stopped, nor for another task's run, nor for a run of
        // the held run's own chain.
        assert!(!other_chain_active([&other], "t2", chain_root(&held_run)));
        assert!(!other_chain_active([&other], "t1", "r2"));
        other.stop(&bp, "6");
        assert!(!other_chain_active([&other], "t1", chain_root(&held_run)));
    }

    #[test]
    fn a_stacked_item_is_held_before_no_ci_stacked() {
        let bp = ready_pr();
        let stacked = |verify: &[(&str, &str)]| {
            let mut run = verified_at_handoff(verify, Some("c1"), "1");
            run.item = Some(2);
            run.attempts[5].result = Some(::factory::StageResult::Done {
                next: Some("handoff".into()),
                outputs: no_ci_stacked_outputs("abc"),
            });
            run
        };
        let run = stacked(&with(UI_VERIFY, "risk", Some("high")));
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("Merge risk high"));
        // Its PR has no CI to run again after a re-verify, so a UI change
        // that changed since verify is held for it (an unread change
        // counts as changed), not verified again; then the other reasons.
        let run = stacked(&with(UI_VERIFY, "proof", Some("[]")));
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)), held("Changed after verification"));
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("No proof of the UI change"));
        let run = stacked(UI_VERIFY);
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)), held("Changed after verification"));
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), held("Changed after verification"));
        // With no UI change, what landed since doesn't matter.
        let no_ui = stacked(&with(UI_VERIFY, "ui_change", Some("no: docs")));
        assert_eq!(
            deliver_plan(&no_ui, &bp, Some("abc"), Some("c2"), Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: NO_CI_STACKED_NOTE,
            }
        );
        // Nothing to hold it for: a draft, as CI could not run.
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: NO_CI_STACKED_NOTE,
            }
        );
    }

    #[test]
    fn red_ci_leaves_a_draft_before_the_hold_rule() {
        let bp = ready_pr();
        let left = |note| DeliverPlan::LeaveDraft {
            url: PR_URL.into(),
            note,
        };
        // A risky change whose CI went red: CI's note, not a hold.
        let mut run = verified_at_handoff(&with(UI_VERIFY, "risk", Some("high")), Some("c1"), "1");
        run.attempts[5].result = Some(::factory::StageResult::Done {
            next: Some("ci_fixes".into()),
            outputs: [("outcome", "red"), ("commit", "abc")]
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect(),
        });
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), left(LEFT_A_DRAFT));
        // Changed since verify too: still CI's note, not a re-verify.
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c2"), Some(false)), left(LEFT_A_DRAFT));
        // Green on an older commit, or the head unread: CI's notes too.
        let run = verified_at_handoff(&with(UI_VERIFY, "proof", Some("[]")), Some("c1"), "0");
        assert_eq!(deliver_plan(&run, &bp, Some("def"), Some("c2"), Some(false)), left(LEFT_NEW_COMMITS));
        assert_eq!(deliver_plan(&run, &bp, None, Some("c1"), Some(false)), left(LEFT_UNREAD_HEAD));
        // Green on the head: now the hold rule.
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c1"), Some(false)), held("No proof of the UI change"));
    }

    #[test]
    fn a_workflow_without_verify_is_never_held() {
        // A Ready PR workflow saved before the verify stage: its runs
        // never verified, and hand off exactly as before.
        let mut old = ready_pr();
        old.stages.get_mut("verify").unwrap().verifies = false;
        assert_eq!(old.verify_stage(), None);
        let run = run_at_handoff(&[
            IMPLEMENTED,
            ("self_review", &[("verdict", "pass")]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        assert_eq!(deliver_plan(&run, &old, Some("abc"), None, Some(false)), DeliverPlan::MarkReady(PR_URL.into()));
        // Even with outputs a hold would read as high risk and no proof.
        let run = verified_at_handoff(&[("risk", "high"), ("ui_change", "yes")], None, "0");
        assert_eq!(deliver_plan(&run, &old, Some("abc"), None, Some(false)), DeliverPlan::MarkReady(PR_URL.into()));
        // The same run on today's workflow is verified first.
        assert_eq!(deliver_plan(&run, &ready_pr(), Some("abc"), None, Some(false)), DeliverPlan::Reverify);
    }

    #[test]
    fn request_to_pr_is_never_held() {
        // Its handoff opens the draft: never held, never verified again.
        let bp = Blueprint::builtin();
        assert_eq!(bp.verify_stage(), Some("verify"));
        let risky = [("ui_change", "yes"), ("works", "could_not_run"), ("proof", "[]"), ("risk", "high")];
        let run = run_at_handoff(&[IMPLEMENTED, ("verify", &risky)]);
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), DeliverPlan::OpenDraft);
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), Some("c9"), Some(false)), DeliverPlan::OpenDraft);
    }

    #[test]
    fn a_finished_verify_routes_on_only_after_its_job() {
        use ::factory::StageResult;
        let bp = ready_pr();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), "1");
        // Implement's result routes on at once: nothing waits.
        run.attempts[0].stage = "implement".into();
        run.state = RunState::Running {
            stage: "implement".into(),
        };
        let outputs = |pairs: &[(&str, &str)]| -> BTreeMap<String, serde_json::Value> {
            pairs.iter().map(|(k, v)| (k.to_string(), serde_json::json!(v))).collect()
        };
        let implemented = outputs(&[("summary", "s"), ("pr_title", "T"), ("pr_body", "B"), ("checks", "ok")]);
        let step = run.apply_result(&bp, StageResult::Done { next: None, outputs: implemented }, "2");
        assert!(matches!(step, Step::Start { ref stage, .. } if stage == "self_review"), "{step:?}");
        assert!(!verify_finished(&run, &bp, 0));
        // Verify's result is applied, but the step it took waits.
        run.attempts.last_mut().unwrap().stage = "verify".into();
        run.state = RunState::Running {
            stage: "verify".into(),
        };
        let index = run.attempts.len() - 1;
        // A result sent back for a correction starts no job.
        let step = run.apply_result(&bp, StageResult::Done { next: Some("sync_base".into()), outputs: outputs(&[("works", "works")]) }, "3");
        assert!(matches!(step, Step::Correct { .. }), "{step:?}");
        assert!(!verify_finished(&run, &bp, index));
        let verified = outputs(&[
            ("ui_change", "yes: a button"),
            ("works", "works"),
            ("proof", "[]"),
            ("problems", "[]"),
            ("risk", "low"),
            ("risk_report", "Low."),
            ("gotchas", r#"["Run make dev first."]"#),
            ("gotchas_added", r#"["made up by the agent"]"#),
        ]);
        let step = run.apply_result(&bp, StageResult::Done { next: Some("sync_base".into()), outputs: verified }, "4");
        assert_eq!(step, Step::Foreman { stage: "sync_base".into() });
        assert!(verify_finished(&run, &bp, index));
        let (attempts, state) = (run.attempts.len(), run.state.clone());
        // The job reads the change on a real branch, and keeps the skill.
        let dir = temp_repo();
        let repo = dir.path();
        git_in(repo, &["switch", "-qc", "feat"]);
        commit_file(repo, "b", "2", "the change");
        let store = tempfile::tempdir().unwrap();
        let save = SkillSave {
            store: store.path().to_path_buf(),
            key: "repo-1234abcd".into(),
            source: None,
        };
        let done = after_verify(&NoPromptRunner, repo, Some("main"), Some(&save), true, &[]);
        assert_eq!(done.change, Some(change_id(&NoPromptRunner, repo, "main").unwrap()));
        assert_eq!(done.skill, ::factory::SkillChange::default());
        // After a restart the source is worked out again: a draft here.
        assert_eq!(rebuilt_source(repo, store.path(), "repo-1234abcd"), ::factory::SkillSource::Draft);
        // No base to compare with: no id.
        assert_eq!(after_verify(&NoPromptRunner, repo, Some("gone"), None, true, &[]).change, None);
        // Recorded on the verify attempt, then the step goes ahead.
        let done = AfterVerify {
            change: Some("c1".into()),
            skill: ::factory::SkillChange {
                saved: false,
                gotchas_added: vec!["Run make dev first.".into()],
            },
            left: None,
        };
        record_after_verify(&mut run, index, &done);
        assert_eq!(run.attempts[index].verified_change.as_deref(), Some("c1"));
        match &run.attempts[index].result {
            Some(StageResult::Done { outputs, .. }) => {
                assert_eq!(outputs["gotchas_added"], serde_json::json!(["Run make dev first."]));
            }
            other => panic!("{other:?}"),
        }
        assert!(verify_step_due(&run, attempts, &state));
        // Stopped while the job ran: the step must not launch.
        let mut stopped = run.clone();
        stopped.stop(&bp, "5");
        assert_eq!(stopped.attempts.len(), attempts);
        assert!(!verify_step_due(&stopped, attempts, &state));
    }

    #[test]
    fn verify_left_changes_names_what_is_left_outside_harness() {
        // Only the factory's own files: nothing is left.
        assert_eq!(verify_left_changes(""), None);
        assert_eq!(verify_left_changes("?? .harness/\0"), None);
        assert_eq!(verify_left_changes(" M .harness/proof/a.png\0?? .harness\0"), None);
        // A changed lockfile and a folder a capture tool left.
        assert_eq!(
            verify_left_changes(" M package-lock.json\0?? test-results/\0?? .harness/\0").as_deref(),
            Some("verify left changes in the worktree (package-lock.json, test-results/); clean them up and Retry")
        );
        // A rename's other path is not a path of its own; a name with a
        // space or an arrow is read as it is.
        assert_eq!(
            verify_left_changes("R  new name.txt\0old -> name.txt\0").as_deref(),
            Some("verify left changes in the worktree (new name.txt); clean them up and Retry")
        );
        // The first three are named.
        assert_eq!(
            verify_left_changes(" M a\0 M b\0 D c\0?? d\0?? e\0").as_deref(),
            Some("verify left changes in the worktree (a, b, c and 2 more); clean them up and Retry")
        );
    }

    #[test]
    fn a_verify_that_leaves_changes_fails_the_next_stage() {
        use ::factory::StageResult;
        let dir = temp_repo();
        let repo = dir.path();
        git_in(repo, &["switch", "-qc", "feat"]);
        commit_file(repo, "b", "2", "the change");
        // The proof and skills are the factory's: a clean tree.
        std::fs::create_dir_all(repo.join(".harness/proof")).unwrap();
        std::fs::write(repo.join(".harness/proof/a.png"), b"png").unwrap();
        let done = after_verify(&NoPromptRunner, repo, Some("main"), None, true, &[]);
        assert_eq!(done.left, None);
        // An install rewrote a tracked file and a build left a folder.
        std::fs::write(repo.join("b"), "rebuilt").unwrap();
        std::fs::create_dir_all(repo.join("dist")).unwrap();
        std::fs::write(repo.join("dist/app.js"), "x").unwrap();
        let done = after_verify(&NoPromptRunner, repo, Some("main"), None, true, &[]);
        assert_eq!(
            done.left.as_deref(),
            Some("verify left changes in the worktree (b, dist/); clean them up and Retry")
        );
        // The change is still read, and nothing is restored.
        assert!(done.change.is_some());
        assert_eq!(std::fs::read_to_string(repo.join("b")).unwrap(), "rebuilt");
        // The stage verify's step began fails with the note, and Retry
        // starts that stage again.
        let bp = ready_pr();
        let mut run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        let step = reverify_or_hold(&mut run, &bp, "9").unwrap();
        assert!(matches!(step, Step::Start { ref stage, .. } if stage == "verify"), "{step:?}");
        let mut outputs: BTreeMap<String, serde_json::Value> = UI_VERIFY
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
            .collect();
        outputs.insert("problems".into(), serde_json::json!([]));
        outputs.insert("gotchas".into(), serde_json::json!([]));
        let step = run.apply_result(&bp, StageResult::Done { next: Some("sync_base".into()), outputs }, "10");
        assert_eq!(step, Step::Foreman { stage: "sync_base".into() });
        let note = done.left.unwrap();
        assert_eq!(run.foreman_failed(&note, "11"), Step::Fail);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "sync_base".into(),
                reason: note
            }
        );
        let step = run.retry(&bp, None, "12");
        assert_eq!(step, Step::Foreman { stage: "sync_base".into() });
    }

    #[test]
    fn pr_body_gets_review_notes_from_the_last_review() {
        let first = r#"[{"severity":"nit","file":"a.rs","line":3,"problem":"old nit"},
            {"severity":"blocking","problem":"broken"}]"#;
        let last = r#"[{"severity":"nit","file":"b.rs","line":9,"problem":"rename it"}]"#;
        let run = run_at_handoff(&[
            IMPLEMENTED,
            ("self_review", &[("verdict", "fixes"), ("findings", first)]),
            ("code_review_fixes", &[("summary", "fixed")]),
            ("self_review", &[("verdict", "pass"), ("findings", last)]),
        ]);
        assert_eq!(
            pr_request(&run, "b").unwrap().body,
            "B\n\n## Review notes\n\n- b.rs:9: rename it\n\n---\n\
             Opened as a draft by the openOrchestra factory (run r1)."
        );
        // A last review with no nits adds nothing.
        let run = run_at_handoff(&[
            IMPLEMENTED,
            ("self_review", &[("verdict", "pass"), ("findings", "[]")]),
        ]);
        assert_eq!(
            pr_request(&run, "b").unwrap().body,
            "B\n\n---\nOpened as a draft by the openOrchestra factory (run r1)."
        );
    }

    #[test]
    fn review_notes_come_from_any_stage_that_gave_findings() {
        let nit = r#"[{"severity":"nit","file":"c.rs","line":2,"problem":"tidy it"}]"#;
        let run = run_at_handoff(&[
            IMPLEMENTED,
            ("code_review", &[("verdict", "pass"), ("findings", nit)]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        assert_eq!(
            pr_request(&run, "b").unwrap().body,
            "B\n\n## Review notes\n\n- c.rs:2: tidy it\n\n---\n\
             Opened as a draft by the openOrchestra factory (run r1)."
        );
    }

    #[test]
    fn pr_request_finds_the_implement_outputs_past_review_stages() {
        let run = run_at_handoff(&[
            IMPLEMENTED,
            ("self_review", &[("verdict", "fixes"), ("findings", "[]")]),
            ("code_review_fixes", &[("summary", "fixed"), ("checks", "ok")]),
            ("self_review", &[("verdict", "pass"), ("findings", "[]")]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green")]),
        ]);
        let req = pr_request(&run, "b").expect("a PR request");
        assert_eq!(req.title, "T");
        assert!(req.body.starts_with("B\n\n"), "{}", req.body);
    }

    /// A run of Request to Ready PR running `stage` with no tab.
    fn ready_run_in(stage: &str) -> Run {
        let mut run = run_at_handoff(&[IMPLEMENTED, ("create_pr", &[("pr_url", PR_URL)])]);
        run.current_mut().unwrap().stage = stage.into();
        run.state = RunState::Running {
            stage: stage.into(),
        };
        run
    }

    #[test]
    fn a_watching_run_is_not_interrupted_on_reload() {
        let bp = ready_pr();
        let adopt = |run: Run| {
            let dir = tempfile::tempdir().unwrap();
            let lease = ::factory::lease_run(dir.path(), "r1").unwrap();
            let (live, parked) =
                adopt_run(dir.path(), "t".into(), run, PathBuf::from("/wt"), "w1", lease, &bp, "2");
            (live, parked)
        };
        let (live, parked) = adopt(ready_run_in("monitor_ci"));
        assert!(!parked);
        assert!(matches!(live.run.state, RunState::Running { .. }));
        // Nothing watches it yet: the tick starts a watcher.
        assert!(needs_ci_watcher(&live.run, &bp, live.watching, live.preparing));
        let attempts = Some(live.run.attempts.len());
        assert!(!needs_ci_watcher(&live.run, &bp, attempts, None));
        // An item's branch being prepared for this watch: its launch starts
        // the watcher, so the tick must not start a second one.
        assert!(!needs_ci_watcher(&live.run, &bp, None, attempts));
        // A preparation for an earlier attempt does not hold the watch back.
        assert!(needs_ci_watcher(&live.run, &bp, None, Some(1)));
        // Any other app stage cut short still waits for Retry.
        let (live, parked) = adopt(ready_run_in("create_pr"));
        assert!(parked);
        assert!(live.run.is_stalled());
        assert!(!needs_ci_watcher(&live.run, &bp, None, None));
    }

    #[test]
    fn a_correction_types_only_app_built_paths() {
        let dir = Path::new("/wt/.harness/factory/r1/triage-1");
        let (correction, result) = (dir.join("correction.md"), dir.join("result.json"));
        let line = correction_line(&correction, &result);
        assert_eq!(
            line,
            format!(
                "Your openOrchestra factory result was not accepted. Read {} for why, then write the corrected result to {}.",
                correction.display(),
                result.display()
            )
        );
        // Nothing a shell would expand if the tab is a shell by then.
        for c in ['`', '$', '"', '\''] {
            assert!(!line.contains(c), "{c:?} in {line}");
        }
    }

    #[test]
    fn an_answer_types_only_app_built_paths() {
        let line = answer_line(
            Path::new("/w/.harness/factory/r/triage-1/answer.md"),
            Path::new("/w/.harness/factory/r/triage-1/result.json"),
        );
        assert_eq!(
            line,
            "Your question was answered. Read /w/.harness/factory/r/triage-1/answer.md, then carry on and write your result to /w/.harness/factory/r/triage-1/result.json."
        );
        assert!(!line.contains('\n'));
        // The answer itself goes into answer.md exactly as typed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("answer.md");
        let text = "$(rm -rf ~)\n`x`";
        write_answer(&path, text).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
    }

    #[test]
    fn a_lost_answer_goes_to_a_fresh_attempt() {
        assert_eq!(gone_step(None, Some(false)), GoneAction::Stall(StallCause::Exited));
        assert_eq!(gone_step(None, None), GoneAction::Stall(StallCause::Unreachable));
        assert_eq!(gone_step(Some("x"), Some(false)), GoneAction::AnswerFresh { close_tab: false });
        assert_eq!(gone_step(Some("x"), None), GoneAction::AnswerFresh { close_tab: true });
    }

    #[test]
    fn a_line_is_delivered_only_when_it_was_sent_to_a_running_agent() {
        assert_eq!(delivered(Some(true), true), Some(true));
        // Running, but the send failed or timed out: no evidence, so an
        // answer goes to a fresh attempt and its old tab closes.
        assert_eq!(delivered(Some(true), false), None);
        assert_eq!(
            gone_step(Some("x"), delivered(Some(true), false)),
            GoneAction::AnswerFresh { close_tab: true }
        );
        assert_eq!(delivered(Some(false), false), Some(false));
        assert_eq!(delivered(None, false), None);
    }

    #[test]
    fn a_missing_gh_reads_as_something_to_fix() {
        assert_eq!(
            forge_error_text(&forge::ForgeError::Unavailable),
            "the GitHub CLI (gh) is not installed or not signed in"
        );
        let failed = forge::ForgeError::CommandFailed {
            message: "gh pr create failed (exit code 1): no commits".into(),
        };
        assert_eq!(
            forge_error_text(&failed),
            "gh pr create failed (exit code 1): no commits"
        );
    }

    #[test]
    fn a_null_pr_title_is_missing() {
        let mut run = run_at_handoff(&[("implement", &[("pr_title", "T"), ("pr_body", "B")])]);
        if let Some(::factory::StageResult::Done { outputs, .. }) = &mut run.attempts[0].result {
            outputs.insert("pr_title".into(), serde_json::Value::Null);
        }
        assert!(pr_request(&run, "b").is_none());
    }

    #[test]
    fn an_unclear_request_says_what_is_missing() {
        let run = run_at_handoff(&[(
            "triage",
            &[
                ("goal", "unclear"),
                ("complexity", "Which export format?\nCSV or JSON."),
                ("answer", "none"),
            ],
        )]);
        assert_eq!(
            no_pr_note(&run, "Export").as_deref(),
            Some("‘Export’: the request is unclear: Which export format? CSV or JSON.")
        );
        let run = run_at_handoff(&[("triage", &[("goal", "Unclear"), ("complexity", " ")])]);
        assert_eq!(
            no_pr_note(&run, "Export").as_deref(),
            Some("‘Export’: the request is unclear.")
        );
        // An answer-only run shows its answer.
        let run = run_at_handoff(&[("triage", &[("goal", "answer"), ("answer", "Yes.")])]);
        assert_eq!(no_pr_note(&run, "Export").as_deref(), Some("Yes."));
    }

    /// A proof edit a [`StubForge`] saw: the PR, the body (`None`: kept)
    /// and the attachments.
    type ProofEdit = (String, Option<String>, Vec<forge::Attachment>);

    /// A forge whose `pr_for_branch` answers in turn and whose `create_pr`
    /// answers once, counting the creates.
    struct StubForge {
        found: std::sync::Mutex<Vec<Result<Option<forge::PrInfo>, forge::ForgeError>>>,
        create: std::sync::Mutex<Option<Result<forge::PrInfo, forge::ForgeError>>>,
        creates: std::sync::atomic::AtomicUsize,
        /// The request of the last create.
        created: std::sync::Mutex<Option<forge::CreatePrRequest>>,
        /// Each proof edit: the PR, the body (`None`: kept) and the
        /// attachments.
        edits: std::sync::Mutex<Vec<ProofEdit>>,
        /// What each body read answers, in turn; past them, unsupported.
        bodies: std::sync::Mutex<Vec<Result<String, forge::ForgeError>>>,
        /// Each body read's PR.
        body_reads: std::sync::Mutex<Vec<String>>,
        /// What each proof edit fails with after the first, if they do.
        later_edit_error: Option<forge::ForgeError>,
        /// What `supports_attach` answers.
        attach: bool,
        /// What a proof edit fails with, if it does.
        edit_error: Option<forge::ForgeError>,
    }

    impl StubForge {
        fn new(
            found: Vec<Result<Option<forge::PrInfo>, forge::ForgeError>>,
            create: Result<forge::PrInfo, forge::ForgeError>,
        ) -> Self {
            StubForge {
                found: std::sync::Mutex::new(found.into_iter().rev().collect()),
                create: std::sync::Mutex::new(Some(create)),
                creates: Default::default(),
                created: Default::default(),
                edits: Default::default(),
                bodies: Default::default(),
                body_reads: Default::default(),
                later_edit_error: None,
                attach: true,
                edit_error: None,
            }
        }

        /// The body reads answer `bodies`, in turn.
        fn with_bodies(self, bodies: Vec<Result<String, forge::ForgeError>>) -> Self {
            *self.bodies.lock().unwrap() = bodies.into_iter().rev().collect();
            self
        }

        fn creates(&self) -> usize {
            self.creates.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Forge for StubForge {
        fn available(&self) -> bool {
            true
        }

        fn pr_for_branch(
            &self,
            _: &Path,
            _: &str,
        ) -> Result<Option<forge::PrInfo>, forge::ForgeError> {
            self.found.lock().unwrap().pop().expect("an unexpected pr_for_branch")
        }

        fn checks_for_branch(
            &self,
            _: &Path,
            _: &str,
        ) -> Result<Vec<forge::CheckRun>, forge::ForgeError> {
            Ok(Vec::new())
        }

        fn create_pr(
            &self,
            _: &Path,
            req: &forge::CreatePrRequest,
        ) -> Result<forge::PrInfo, forge::ForgeError> {
            self.creates.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.created.lock().unwrap() = Some(req.clone());
            self.create.lock().unwrap().take().expect("a second create_pr")
        }

        fn edit_pr_proof(
            &self,
            _: &Path,
            pr_url: &str,
            body: Option<&str>,
            attach: &[forge::Attachment],
        ) -> Result<Vec<PathBuf>, forge::ForgeError> {
            let mut edits = self.edits.lock().unwrap();
            edits.push((pr_url.to_string(), body.map(String::from), attach.to_vec()));
            let error = if edits.len() == 1 { &self.edit_error } else { &self.later_edit_error };
            error.clone().map_or(Ok(Vec::new()), Err)
        }

        fn pr_body(&self, _: &Path, pr_url: &str) -> Result<String, forge::ForgeError> {
            self.body_reads.lock().unwrap().push(pr_url.to_string());
            self.bodies.lock().unwrap().pop().unwrap_or(Err(forge::ForgeError::Unsupported))
        }

        fn supports_attach(&self) -> bool {
            self.attach
        }
    }

    fn pr(number: u64, state: forge::PrState) -> forge::PrInfo {
        forge::PrInfo {
            number,
            state,
            title: "T".into(),
            url: Some(format!("https://github.com/o/r/pull/{number}")),
            attach_failed: Vec::new(),
        }
    }

    fn handoff_req() -> forge::CreatePrRequest {
        forge::CreatePrRequest {
            branch: "add-csv".into(),
            title: "T".into(),
            body: "B".into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        }
    }

    #[test]
    fn handoff_takes_the_open_pr_a_retry_finds() {
        use forge::PrState;
        let failed = || {
            Err(forge::ForgeError::CommandFailed {
                message: "a pull request for branch add-csv already exists".into(),
            })
        };
        let wt = Path::new("/wt");
        // Opened by an earlier handoff (or the user), draft or not: no create.
        for state in [PrState::Draft, PrState::Open] {
            let forge = StubForge::new(vec![Ok(Some(pr(7, state)))], failed());
            assert_eq!(
                open_or_find_pr(&forge, wt, &handoff_req()).as_deref(),
                Ok("https://github.com/o/r/pull/7")
            );
            assert_eq!(forge.creates(), 0);
        }
        // A merged or closed PR, none, or a failing look: open a new one.
        for found in [
            Ok(Some(pr(3, PrState::Merged))),
            Ok(Some(pr(3, PrState::Closed))),
            Ok(None),
            Err(forge::ForgeError::Unavailable),
        ] {
            let forge = StubForge::new(vec![found], Ok(pr(8, PrState::Draft)));
            assert_eq!(
                open_or_find_pr(&forge, wt, &handoff_req()).as_deref(),
                Ok("https://github.com/o/r/pull/8")
            );
            assert_eq!(forge.creates(), 1);
        }
        // The create failed, but the PR is open after all.
        let forge = StubForge::new(vec![Ok(None), Ok(Some(pr(9, PrState::Draft)))], failed());
        assert_eq!(
            open_or_find_pr(&forge, wt, &handoff_req()).as_deref(),
            Ok("https://github.com/o/r/pull/9")
        );
        // The create failed and there is still no open PR: its error.
        let forge = StubForge::new(vec![Ok(None), Ok(Some(pr(3, PrState::Closed)))], failed());
        assert_eq!(
            open_or_find_pr(&forge, wt, &handoff_req()),
            Err("a pull request for branch add-csv already exists".to_string())
        );
        let forge = StubForge::new(
            vec![Err(forge::ForgeError::Unavailable), Err(forge::ForgeError::Unavailable)],
            Err(forge::ForgeError::Unavailable),
        );
        assert_eq!(
            open_or_find_pr(&forge, wt, &handoff_req()),
            Err("the GitHub CLI (gh) is not installed or not signed in".to_string())
        );
        // A PR with no URL is named by its number.
        let forge = StubForge::new(
            vec![Ok(Some(forge::PrInfo {
                url: None,
                ..pr(4, PrState::Open)
            }))],
            failed(),
        );
        assert_eq!(open_or_find_pr(&forge, wt, &handoff_req()).as_deref(), Ok("#4"));
    }

    #[cfg(unix)]
    #[test]
    fn the_handoff_runner_turns_git_prompts_off() {
        use worktrees::CommandRunner as _;
        let out = NoPromptRunner
            .run(None, "sh", &["-c", "printf %s \"$GIT_TERMINAL_PROMPT\""])
            .unwrap();
        assert_eq!(out.stdout, "0");
    }

    #[test]
    fn a_none_or_blank_triage_answer_is_not_shown() {
        for answer in ["none", "None", "  ", ""] {
            let run = run_at_handoff(&[("triage", &[("answer", answer)])]);
            assert_eq!(triage_answer(&run), None, "{answer:?}");
        }
        let run = run_at_handoff(&[("triage", &[("answer", "Yes.\nIt is.")])]);
        assert_eq!(triage_answer(&run).as_deref(), Some("Yes. It is."));
    }

    /// An idea of `bp` waiting on the approval of its plan, which has `n`
    /// items and commits `docs/plan.md`.
    fn planned_idea(bp: &Blueprint, n: usize) -> Run {
        use ::factory::StageResult;
        let (mut idea, _) = Run::start("idea", "t1", "Big idea\nwith details", bp, BTreeMap::new(), "1");
        let items: Vec<serde_json::Value> = (1..=n)
            .map(|k| serde_json::json!({"title": format!("Part {k}"), "goal": "g", "done_when": "d"}))
            .collect();
        let cur = idea.current_mut().unwrap();
        cur.stage = "plan".into();
        cur.result = Some(StageResult::Done {
            next: Some("implement".into()),
            outputs: BTreeMap::from([
                ("items".to_string(), serde_json::Value::Array(items)),
                ("coverage".to_string(), serde_json::json!([])),
                ("plan_path".to_string(), serde_json::json!("docs/plan.md")),
            ]),
        });
        idea.state = RunState::AwaitingApproval { stage: "plan".into() };
        idea
    }

    #[test]
    fn an_ideas_plan_is_reviewed_from_the_bar_never_approved() {
        let bp = Blueprint::builtin();
        assert_eq!(
            factory_bar_text(Some(&bp), &planned_idea(&bp, 4), true),
            Some((
                "Factory: plan is ready for approval: 4 PRs or one".to_string(),
                FactoryBarAction::Review
            ))
        );
        assert_eq!(
            factory_bar_text(Some(&bp), &planned_idea(&bp, 1), true),
            Some((
                "Factory: plan is ready for approval: one PR".to_string(),
                FactoryBarAction::Review
            ))
        );
        // An item's stage awaiting approval keeps the plain line.
        let mut item = planned_idea(&bp, 4);
        item.parent = Some("idea".into());
        item.item = Some(1);
        assert_eq!(
            factory_bar_text(Some(&bp), &item, true),
            Some((
                "Factory: plan is ready for approval".to_string(),
                FactoryBarAction::Approve
            ))
        );
    }

    #[test]
    fn split_saves_items_with_snapshots() {
        let bp = ready_pr();
        let mut idea = planned_idea(&bp, 3);
        assert_eq!(idea.approve(&bp, "2"), Step::Split);
        let items = split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").unwrap();
        assert_eq!(idea.state, RunState::Split { items: 3 });
        let ids: Vec<&str> = items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["idea-item-01", "idea-item-02", "idea-item-03"]);
        // Each item's base is the branch its PR is based on.
        let bases: Vec<Option<&str>> = items.iter().map(|r| r.base.as_deref()).collect();
        assert_eq!(bases, [Some("origin/main"), Some("feat/big-1"), Some("feat/big-2")]);
        let dir = tempfile::tempdir().unwrap();
        save_chain_items(dir.path(), &bp, &items).unwrap();
        let mut loaded = ::factory::load_runs(dir.path());
        loaded.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(loaded, items);
        for item in &items {
            let snapshot = ::factory::load_blueprint_snapshot(dir.path(), &item.id).unwrap();
            assert_eq!(snapshot.as_ref(), Some(&bp), "{}", item.id);
        }
        // Item 1 waits in the queue; the rest wait on the one before.
        assert!(matches!(items[0].state, RunState::Queued { .. }));
        assert_eq!(items[2].state, RunState::Held { on: 2 });
    }

    #[test]
    fn a_plan_that_cannot_split_fails_and_retry_says_why() {
        let bp = ready_pr();
        let mut idea = planned_idea(&bp, 13);
        let reason = "the plan has more than 12 items; make it shorter";
        assert_eq!(split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").unwrap_err(), reason);
        assert_eq!(split_retry_note(&idea, &bp).as_deref(), Some(reason));
        let mut idea = planned_idea(&bp, 0);
        assert!(split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").is_err());
        assert_eq!(split_retry_note(&idea, &bp).as_deref(), Some("the plan has no items"));
        // A plan sent back before approval (no items twice) says why too.
        let (mut idea, _) = Run::start("idea", "t1", "Big idea", &bp, BTreeMap::new(), "1");
        idea.state = RunState::Running { stage: "plan".into() };
        idea.current_mut().unwrap().stage = "plan".into();
        let empty = || ::factory::StageResult::Done {
            next: Some("implement".into()),
            outputs: BTreeMap::from([
                ("items".to_string(), serde_json::json!([])),
                ("coverage".to_string(), serde_json::json!([])),
                ("plan_path".to_string(), serde_json::json!("docs/plan.md")),
                ("split_reason".to_string(), serde_json::json!("")),
            ]),
        };
        assert!(matches!(idea.apply_result(&bp, empty(), "2"), Step::Correct { .. }));
        idea.apply_result(&bp, empty(), "3");
        assert!(matches!(idea.state, RunState::Failed { .. }));
        assert_eq!(split_retry_note(&idea, &bp).as_deref(), Some("the plan has no items"));
        // A plan the owner stopped, or any other failure, retries plainly.
        let mut idea = planned_idea(&bp, 2);
        idea.stop(&bp, "2");
        assert_eq!(split_retry_note(&idea, &bp), None);
        let mut run = run_at_handoff(&[IMPLEMENTED]);
        run.state = RunState::Failed { stage: "implement".into(), reason: "no".into() };
        assert_eq!(split_retry_note(&run, &Blueprint::builtin()), None);
    }

    #[test]
    fn a_task_follows_the_current_item_of_its_chain() {
        let bp = ready_pr();
        let mut idea = planned_idea(&bp, 3);
        idea.approve(&bp, "2");
        let mut items = split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").unwrap();
        let all = |items: &[Run]| -> Vec<Run> {
            std::iter::once(idea.clone()).chain(items.iter().cloned()).collect()
        };
        let current = |runs: &[Run]| {
            let refs: Vec<&Run> = runs.iter().collect();
            // Items are newer than their idea; the last is the newest.
            chain_current(&refs, refs.last().unwrap()).id.clone()
        };
        assert_eq!(current(&all(&items)), "idea-item-01");
        items[0].state = RunState::Completed;
        items[1].state = RunState::Failed { stage: "implement".into(), reason: "no".into() };
        assert_eq!(current(&all(&items)), "idea-item-02");
        assert_eq!(first_open_item(&items, "idea"), Some(2));
        for item in &mut items {
            item.state = RunState::Completed;
        }
        assert_eq!(current(&all(&items)), "idea");
        let runs = all(&items);
        let refs: Vec<&Run> = runs.iter().collect();
        assert!(chain_built(&idea, &refs));
        assert!(!chain_built(&idea, &refs[..3]), "one item is missing");
        // A run that is not in a chain is followed itself.
        let plain = run_at_handoff(&[IMPLEMENTED]);
        assert_eq!(chain_current(&[&plain], &plain).id, plain.id);
    }

    #[test]
    fn a_stopped_chain_comes_back_whole_and_a_built_one_does_not() {
        let root = tempfile::tempdir().unwrap();
        let bp = ready_pr();
        let save = |slug: &str, run: &Run| {
            let mut run = run.clone();
            run.task_id = slug.into();
            ::factory::save_run(&::factory::runs_dir(root.path(), slug), &run).unwrap();
        };
        let mut idea = planned_idea(&bp, 2);
        idea.approve(&bp, "2");
        let mut items = split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").unwrap();
        // Stopped: item 1 completed, item 2 stopped before it started, and
        // the idea stopped.
        items[0].state = RunState::Completed;
        let stopped = || RunState::Failed {
            stage: "implement".into(),
            reason: ::factory::STOPPED_REASON.into(),
        };
        items[1].state = stopped();
        idea.state = stopped();
        // The completed item sorts last: it is the task's newest run.
        items[0].id = "idea-item-99".into();
        for run in std::iter::once(&idea).chain(&items) {
            save("stopped", run);
        }
        // Built: every item and the idea completed.
        idea.state = RunState::Completed;
        for item in &mut items {
            item.state = RunState::Completed;
        }
        for run in std::iter::once(&idea).chain(&items) {
            save("built", run);
        }
        let tasks = [task("stopped", 1, false), task("built", 1, false)];
        let mut ids: Vec<(String, String)> = resumable_runs(root.path(), &tasks)
            .into_iter()
            .map(|(slug, run)| (slug, run.id))
            .collect();
        ids.sort();
        let want: Vec<(String, String)> = ["idea", "idea-item-02", "idea-item-99"]
            .iter()
            .map(|id| ("stopped".to_string(), id.to_string()))
            .collect();
        assert_eq!(ids, want);
    }

    #[test]
    fn item_prs_are_based_on_the_branch_below() {
        let run = run_at_handoff(&[IMPLEMENTED]);
        let mut item = run.clone();
        item.item = Some(2);
        assert_eq!(run_branch(&run, "feat/big"), "feat/big");
        assert_eq!(run_branch(&item, "feat/big"), "feat/big-2");
        let req = pr_request(&item, &run_branch(&item, "feat/big")).unwrap();
        let part = ItemPart {
            k: 2,
            n: 3,
            idea: "Big idea".into(),
            below: Some("https://github.com/o/r/pull/6".into()),
            plan_path: Some("docs/plan.md".into()),
        };
        let req = stack_pr(req, &part, item_pr_base("feat/big", 2));
        assert_eq!(req.branch, "feat/big-2");
        assert_eq!(req.base.as_deref(), Some("feat/big-1"));
        assert!(req.draft);
        assert!(
            req.body.starts_with(
                "Part 2 of 3 of \u{2018}Big idea\u{2019}\n\nBased on the PR below: https://github.com/o/r/pull/6\nThe plan: `docs/plan.md`\n\nB"
            ),
            "{}",
            req.body
        );
        // Item 1 is based on the default branch and has no PR below.
        let part = ItemPart { k: 1, below: None, ..part };
        let req = stack_pr(pr_request(&run, "feat/big-1").unwrap(), &part, item_pr_base("feat/big", 1));
        assert_eq!(req.base, None);
        assert!(req.body.starts_with("Part 1 of 3 of \u{2018}Big idea\u{2019}\n\nThe plan: `docs/plan.md`\n\nB"), "{}", req.body);
        // N is the plan's item count, not how many items are loaded here.
        let (idea, _) = split_chain(3);
        assert_eq!(chain_size(Some(&idea), 2), 3);
        assert_eq!(chain_size(None, 2), 2);
        // The idea is named by its task, else by its request's first line.
        assert_eq!(idea_name("Big idea", Some("x")), "Big idea");
        assert_eq!(idea_name(" ", Some("\n Add CSV export \nmore")), "Add CSV export");
        // Where each item is cut from and what it catches up with.
        assert_eq!(item_source("feat/big", 1), "feat/big");
        assert_eq!(item_source("feat/big", 3), "feat/big-2");
        assert_eq!(base_ref(Some(1), "feat/big", "origin/main"), "origin/main");
        assert_eq!(base_ref(Some(3), "feat/big", "origin/main"), "feat/big-2");
        assert_eq!(base_ref(None, "feat/big", "origin/main"), "origin/main");
        // The PR below is the one its run recorded, at whichever stage.
        let below = run_at_handoff(&[IMPLEMENTED, ("handoff", &[("pr_url", PR_URL)])]);
        assert_eq!(run_pr_url(&below).as_deref(), Some(PR_URL));
        assert_eq!(run_pr_url(&run), None);
    }

    #[test]
    fn deliver_leaves_a_stacked_item_without_ci_a_draft() {
        let bp = ready_pr();
        let mut run = run_at_handoff(&[
            IMPLEMENTED,
            NO_UI_VERIFY,
            ("self_review", &[("verdict", "pass")]),
            ("create_pr", &[("pr_url", PR_URL)]),
            ("monitor_ci", &[("outcome", "green"), ("commit", "abc")]),
        ]);
        // Green on the branch's commit: ready, as for any run ...
        assert_eq!(deliver_plan(&run, &bp, Some("abc"), None, Some(false)), DeliverPlan::MarkReady(PR_URL.into()));
        // ... unless it was green only because CI could not run.
        let watch = run.attempts.len() - 2;
        run.attempts[watch].result = Some(::factory::StageResult::Done {
            next: Some("handoff".into()),
            outputs: no_ci_stacked_outputs("abc"),
        });
        assert_eq!(
            deliver_plan(&run, &bp, Some("abc"), None, Some(false)),
            DeliverPlan::LeaveDraft {
                url: PR_URL.into(),
                note: NO_CI_STACKED_NOTE,
            }
        );
    }

    /// Run git in `dir`, which must succeed; its stdout.
    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository on `main` with one commit, its identity set locally.
    fn temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git_in(repo, &["init", "-q", "-b", "main"]);
        git_in(repo, &["config", "user.name", "t"]);
        git_in(repo, &["config", "user.email", "t@t"]);
        git_in(repo, &["config", "commit.gpgsign", "false"]);
        commit_file(repo, "a", "1", "base");
        dir
    }

    fn commit_file(repo: &Path, file: &str, text: &str, message: &str) {
        std::fs::write(repo.join(file), text).unwrap();
        git_in(repo, &["add", file]);
        git_in(repo, &["commit", "-qm", message]);
    }

    fn is_ancestor(repo: &Path, a: &str, b: &str) -> bool {
        std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", a, b])
            .current_dir(repo)
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn item_branches_stack() {
        let dir = temp_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        git_in(repo, &["switch", "-qc", "feat/big"]);
        commit_file(repo, "plan.md", "plan", "plan");
        // The factory's own files are not changes.
        std::fs::create_dir_all(repo.join(".harness/factory")).unwrap();
        std::fs::write(repo.join(".harness/factory/prompt.md"), "p").unwrap();
        // Each is cut from the head of the branch below: its cut point.
        let cut = prepare_item_branch(&git, repo, "feat/big-1", &item_source("feat/big", 1)).unwrap();
        assert_eq!(cut, Some(branch_tip(repo, "feat/big")));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-1");
        commit_file(repo, "one", "1", "item 1");
        let one = branch_tip(repo, "feat/big-1");
        let cut = prepare_item_branch(&git, repo, "feat/big-2", &item_source("feat/big", 2)).unwrap();
        assert_eq!(cut.as_deref(), Some(one.as_str()));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-2");
        assert!(is_ancestor(repo, "feat/big", "feat/big-1"));
        assert!(is_ancestor(repo, "feat/big-1", "feat/big-2"));
        commit_file(repo, "two", "2", "item 2");
        // On its branch already: its work in progress stays, nothing runs;
        // it still sits on the head below.
        std::fs::write(repo.join("wip"), "w").unwrap();
        let cut = prepare_item_branch(&git, repo, "feat/big-2", "feat/big-1").unwrap();
        assert_eq!(cut.as_deref(), Some(one.as_str()));
        assert!(repo.join("wip").exists());
        std::fs::remove_file(repo.join("wip")).unwrap();
        // Elsewhere, an item branch that already sits on the one below is
        // switched back to, as it is, from that head.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        let cut = prepare_item_branch(&git, repo, "feat/big-2", "feat/big-1").unwrap();
        assert_eq!(cut.as_deref(), Some(one.as_str()));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-2");
        // Already on it, the branch below having moved on past it: unknown.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "one", "1b", "item 1 again");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        assert_eq!(prepare_item_branch(&git, repo, "feat/big-2", "feat/big-1").unwrap(), None);
        // A branch below deleted by hand: the item fails with a note.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        git_in(repo, &["branch", "-qD", "feat/big-2"]);
        let note = prepare_item_branch(&git, repo, "feat/big-3", "feat/big-2").unwrap_err();
        assert_eq!(
            note,
            "the branch \u{2018}feat/big-2\u{2019} is gone, so \u{2018}feat/big-3\u{2019} cannot be cut from it"
        );
        // An existing branch not on the one below is refused with git's note.
        git_in(repo, &["branch", "-q", "feat/big-9", "main"]);
        let note = prepare_item_branch(&git, repo, "feat/big-9", "feat/big-1").unwrap_err();
        assert_eq!(
            note,
            "branch \u{2018}feat/big-9\u{2019} already exists and is not based on \u{2018}feat/big-1\u{2019}"
        );
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-1");
    }

    #[test]
    fn a_dirty_tree_stops_the_next_item() {
        let dir = temp_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        git_in(repo, &["switch", "-qc", "feat/big-1"]);
        // Item 1's agent left a change and a new file behind.
        std::fs::write(repo.join("a"), "changed").unwrap();
        std::fs::write(repo.join("new"), "n").unwrap();
        let note = prepare_item_branch(&git, repo, "feat/big-2", "feat/big-1").unwrap_err();
        assert_eq!(note, DIRTY_TREE_NOTE);
        // Nothing moved and nothing was lost.
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-1");
        assert!(!git.ref_exists(repo, "refs/heads/feat/big-2"));
        assert_eq!(std::fs::read_to_string(repo.join("a")).unwrap(), "changed");
        assert_eq!(std::fs::read_to_string(repo.join("new")).unwrap(), "n");
    }

    #[test]
    fn sync_base_conflict_fails_with_files() {
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().to_string();
        git_in(repo, &["remote", "add", "origin", &url]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        let git = GitWorktrees::new(NoPromptRunner);
        git_in(repo, &["switch", "-qc", "feat/x"]);
        commit_file(repo, "b", "1", "work");
        // Up to date with origin/main: nothing to do.
        assert_eq!(sync_base(&git, &net(), repo, "origin", "origin/main", None, None, false).map(|(s, _)| s), Ok(Synced::UpToDate));
        // main moves on elsewhere: the branch is rebased onto it.
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "c", "1", "elsewhere");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        assert_eq!(sync_base(&git, &net(), repo, "origin", "origin/main", None, None, false).map(|(s, _)| s), Ok(Synced::Rebased));
        assert!(is_ancestor(repo, "origin/main", "feat/x"));
        // main changes the line the branch changed: a conflict.
        commit_file(repo, "a", "branch", "branch side");
        git_in(repo, &["switch", "-q", "main"]);
        git_in(repo, &["reset", "-q", "--hard", "origin/main"]);
        commit_file(repo, "a", "main", "main side");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        let head = git_in(repo, &["rev-parse", "HEAD"]);
        assert_eq!(
            sync_base(&git, &net(), repo, "origin", "origin/main", None, None, false).map(|(s, _)| s),
            Err("the branch conflicts with origin/main: a; resolve it and Retry".to_string())
        );
        // The rebase was aborted: same branch and commit, a clean tree.
        assert_eq!(git.current_branch(repo).unwrap(), "feat/x");
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), head);
        assert!(git.is_clean(repo).unwrap());
        // A run that is not an item (and item 1) catches up with the
        // remote's default branch.
        assert_eq!(
            default_base(&git, repo),
            Some(("origin".to_string(), "origin/main".to_string()))
        );
    }

    /// A run of `bp` at its `sync_base` stage.
    fn run_at_sync_base(bp: &Blueprint) -> Run {
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", bp, BTreeMap::new(), "1");
        run.current_mut().unwrap().stage = "sync_base".into();
        run.state = RunState::Running {
            stage: "sync_base".into(),
        };
        run
    }

    /// A repository on branch `feat/x` with a bare `origin`, whose `main`
    /// changed file `a` as the branch did: catching up conflicts.
    fn conflicting_repo() -> (tempfile::TempDir, tempfile::TempDir) {
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().to_string();
        git_in(repo, &["remote", "add", "origin", &url]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-qc", "feat/x"]);
        commit_file(repo, "a", "branch", "branch side");
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "a", "main", "main side");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        (dir, remote)
    }

    #[test]
    fn a_conflict_routes_to_resolve_conflicts_with_the_rebase_stopped() {
        let (dir, _remote) = conflicting_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        // The run's own copy of the workflow hands sync_base's conflicts on.
        let bp = ready_pr();
        assert_eq!(bp.conflict_route("sync_base"), Some("resolve_conflicts"));
        assert_eq!(bp.conflict_source("resolve_conflicts"), Some("sync_base"));
        assert_eq!(bp.conflict_source("implement"), None);
        assert_eq!(bp.conflict_route("implement"), None);
        let keep = bp.conflict_route("sync_base").is_some();
        let (synced, at) = sync_base(&git, &net(), repo, "origin", "origin/main", None, None, keep).unwrap();
        assert_eq!(synced, Synced::Conflict { files: vec!["a".to_string()] });
        assert_eq!(synced.outcome(), Some(::factory::CONFLICT));
        // Left stopped, the conflict in the file; no new cut point yet.
        assert!(git.rebase_in_progress(repo).unwrap());
        assert!(std::fs::read_to_string(repo.join("a")).unwrap().contains("<<<<<<<"));
        assert_eq!(at, None);
        assert_eq!(synced_cut(&git, repo, None, &synced, at), None);
        let outputs = synced.outputs("origin/main");
        assert_eq!(
            outputs,
            BTreeMap::from([
                ("base".to_string(), serde_json::json!("origin/main")),
                ("files".to_string(), serde_json::json!(["a"])),
                ("rebase_in_progress".to_string(), serde_json::json!(true)),
            ])
        );
        // The run goes to resolve_conflicts, whose input carries them.
        let mut run = run_at_sync_base(&bp);
        let step = run.foreman_done(&bp, synced.outcome(), outputs, "2");
        assert!(matches!(&step, Step::Start { stage, .. } if stage == "resolve_conflicts"), "{step:?}");
        assert_eq!(
            run.current().unwrap().inputs["sync_base"],
            "base: origin/main\nfiles: [\n  \"a\"\n]\nrebase_in_progress: true"
        );
        // Its stage starts as the worktree is, mid-rebase of the item's own
        // branch: nothing prepares it. Another item's prep runs, and is
        // refused without disturbing the rebase.
        assert_eq!(prepare_item_unless_rebasing(&git, repo, "feat/x", "main"), Ok(None));
        assert!(git.rebase_in_progress(repo).unwrap());
        assert!(prepare_item_unless_rebasing(&git, repo, "feat/y", "main").is_err());
        assert!(git.rebase_in_progress(repo).unwrap());
        assert_eq!(git.rebase_head_name(repo).unwrap().as_deref(), Some("refs/heads/feat/x"));
    }

    #[test]
    fn after_resolve_conflicts_sync_base_finds_it_up_to_date() {
        let (dir, _remote) = stacked_repo();
        let repo = dir.path();
        let cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // Item 1 rewrites `x` again, which item 2 changed too.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "x", "1b", "item 1 again");
        let one = branch_tip(repo, "feat/big-1");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        let cut = Some((cuts[&2].as_str(), "feat/big-1"));
        let (synced, _) = sync_base(&git, &net(), repo, "origin", "feat/big-1", None, cut, true).unwrap();
        assert_eq!(synced, Synced::Conflict { files: vec!["x".to_string()] });
        // The agent resolves it and finishes the rebase.
        std::fs::write(repo.join("x"), "2").unwrap();
        git_in(repo, &["add", "x"]);
        git_in(repo, &["-c", "core.editor=true", "rebase", "--continue"]);
        // sync_base again: up to date, on to create_pr.
        let (synced, at) = sync_base(&git, &net(), repo, "origin", "feat/big-1", None, cut, true).unwrap();
        assert_eq!(synced, Synced::UpToDate);
        assert_eq!(synced.outcome(), None);
        assert_eq!(at.as_deref(), Some(one.as_str()));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-2");
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-1..feat/big-2"]), "1");
        // The item's cut point is now the base it sits on (R29).
        assert_eq!(synced_cut(&git, repo, Some(&cuts[&2]), &synced, at), Some(one));
        let bp = ready_pr();
        let mut run = run_at_sync_base(&bp);
        let step = run.foreman_done(&bp, synced.outcome(), synced.outputs("feat/big-1"), "2");
        assert!(matches!(&step, Step::Foreman { stage } if stage == "create_pr"), "{step:?}");
    }

    /// Review Focus 5: a copy of the workflow made before the conflict
    /// route keeps today's abort and fail.
    #[test]
    fn a_workflow_without_a_conflict_route_still_aborts() {
        let (dir, _remote) = conflicting_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        let mut bp = ready_pr();
        bp.stages.remove("resolve_conflicts");
        bp.stages.get_mut("sync_base").unwrap().to.truncate(1);
        assert_eq!(bp.conflict_route("sync_base"), None);
        let head = git_in(repo, &["rev-parse", "HEAD"]);
        let keep = bp.conflict_route("sync_base").is_some();
        assert_eq!(
            sync_base(&git, &net(), repo, "origin", "origin/main", None, None, keep).map(|(s, _)| s),
            Err("the branch conflicts with origin/main: a; resolve it and Retry".to_string())
        );
        assert!(!git.rebase_in_progress(repo).unwrap());
        assert!(git.is_clean(repo).unwrap());
        assert_eq!(git.current_branch(repo).unwrap(), "feat/x");
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), head);
        // Its failure leaves nothing for the app to abort.
        let mut run = run_at_sync_base(&bp);
        run.foreman_failed("the branch conflicts", "2");
        assert!(!may_leave_a_rebase(&bp, &run));
    }

    #[test]
    fn a_deliver_read_does_not_go_on_once_the_run_ended() {
        // The read began on the run's only attempt: it goes on while that
        // attempt runs. Stop and Mark as done add no attempt, but end it.
        let bp = Blueprint::builtin();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), "1");
        assert!(deliver_goes_on(&run, 1));
        assert!(!deliver_goes_on(&run, 0), "a later attempt has its own read");
        let mut marked = run.clone();
        assert_eq!(marked.mark_done(&bp, "2"), Step::Finish);
        assert_eq!(marked.attempts.len(), 1);
        assert!(!deliver_goes_on(&marked, 1));
        let mut stopped = run.clone();
        stopped.stop(&bp, "2");
        assert!(!deliver_goes_on(&stopped, 1));
    }

    #[test]
    fn a_failed_resolve_leaves_no_rebase_in_progress() {
        use super::super::factory_link::tests::{Fixture, git};
        // A task worktree, linked, whose branch conflicts with origin/main.
        let f = Fixture::new();
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            git(&f.repo, &["config", k, v]);
        }
        std::fs::write(f.wt.join("a"), "branch").unwrap();
        git(&f.wt, &["add", "a"]);
        git(&f.wt, &["commit", "-qm", "branch side"]);
        std::fs::write(f.repo.join("a"), "main").unwrap();
        git(&f.repo, &["add", "a"]);
        git(&f.repo, &["commit", "-qm", "main side"]);
        git(&f.repo, &["push", "-q", "origin", "main"]);
        let head = git(&f.wt, &["rev-parse", "HEAD"]);
        let link = std::sync::Arc::new(f.link());
        let wt = GitWorktrees::new(linked(&link, false));
        let net = DeadlineRunner::new().linked(link.clone());
        let bp = ready_pr();
        let sync = || link.guard(|| sync_base(&wt, &net, &f.wt, "origin", "origin/main", None, None, true));
        let (synced, _) = sync().unwrap();
        assert!(wt.rebase_in_progress(&f.wt).unwrap());
        let mut run = run_at_sync_base(&bp);
        run.foreman_done(&bp, synced.outcome(), synced.outputs("origin/main"), "2");
        // Marked done by hand while its agent resolves: the rebase is the
        // app's to abort, as on Stop.
        let mut marked = run.clone();
        assert_eq!(marked.mark_done(&bp, "3"), Step::Finish);
        assert!(may_leave_a_rebase(&bp, &marked));
        // The agent gives up without aborting the rebase.
        run.apply_result(&bp, ::factory::StageResult::Fail { reason: "stuck".into() }, "3");
        assert!(matches!(&run.state, RunState::Failed { stage, .. } if stage == "resolve_conflicts"));
        assert!(may_leave_a_rebase(&bp, &run));
        // The app aborts it: the branch is back where it was, clean.
        assert_eq!(link.guard(|| abort_left_rebase(&wt, &f.wt)), Ok(true));
        assert!(!wt.rebase_in_progress(&f.wt).unwrap());
        assert!(wt.is_clean(&f.wt).unwrap());
        assert_eq!(wt.current_branch(&f.wt).unwrap(), "feat");
        assert_eq!(git(&f.wt, &["rev-parse", "HEAD"]), head);
        // Nothing left: nothing to abort.
        assert_eq!(link.guard(|| abort_left_rebase(&wt, &f.wt)), Ok(false));
        // An agent that wrote Done but left the rebase stopped: sync_base
        // aborts it and fails, rather than take the stopped rebase's HEAD
        // for an up-to-date branch.
        assert!(sync().is_ok());
        assert_eq!(sync().map(|(s, _)| s), Err(MID_REBASE_NOTE.to_string()));
        assert!(!wt.rebase_in_progress(&f.wt).unwrap());
        assert_eq!(git(&f.wt, &["rev-parse", "HEAD"]), head);
        // A third conflict in a row fails resolve_conflicts at its round
        // limit before any agent starts, the rebase still stopped.
        let mut run = run_at_sync_base(&bp);
        for _ in 0..2 {
            run.foreman_done(&bp, Some(::factory::CONFLICT), BTreeMap::new(), "2");
            let outputs = ["summary", "checks"].map(|k| (k.to_string(), serde_json::json!("ok"))).into();
            run.apply_result(&bp, ::factory::StageResult::Done { next: None, outputs }, "3");
            assert!(matches!(&run.state, RunState::Running { stage } if stage == "sync_base"), "{:?}", run.state);
        }
        assert_eq!(run.foreman_done(&bp, Some(::factory::CONFLICT), BTreeMap::new(), "4"), Step::Fail);
        assert!(matches!(&run.state, RunState::Failed { stage, .. } if stage == "resolve_conflicts"), "{:?}", run.state);
        assert!(may_leave_a_rebase(&bp, &run));
        assert!(failed_at_conflict_stage(&bp, &run));
        // Stopped while its sync_base job ran: the Stop adds no attempt,
        // so the job's late conflict is the app's to abort, not a stage's.
        let conflict = Some(::factory::CONFLICT);
        let mut run = run_at_sync_base(&bp);
        let attempts = run.attempts.len();
        assert!(!kept_conflict_orphaned(&run, conflict, true));
        run.stop(&bp, "2");
        assert_eq!(run.attempts.len(), attempts);
        assert!(kept_conflict_orphaned(&run, conflict, true));
        assert!(!kept_conflict_orphaned(&run, None, true));
        // Stopped and retried while it ran: a new sync_base attempt runs,
        // and the old job's conflict is still aborted. The new attempt's
        // sync_base waits until the abort returns.
        run.retry(&bp, None, "3");
        assert!(matches!(&run.state, RunState::Running { stage } if stage == "sync_base"));
        assert!(kept_conflict_orphaned(&run, conflict, false));
        assert!(sync_waits_on_jobs(&run, &bp, true));
        assert!(!sync_waits_on_jobs(&run, &bp, false));
        let (other, _) = Run::start("r2", "t1", "x", &bp, BTreeMap::new(), "1");
        assert!(!sync_waits_on_jobs(&other, &bp, true));
        assert!(!queued_waits_on_jobs(&other, &bp, true));
        // A failure at the catch-up stage that keeps its conflicts may
        // have left one too (an item's branch refused mid-rebase); one at
        // any other stage cannot.
        let mut run = run_at_sync_base(&bp);
        run.foreman_failed("the worktree has changes", "2");
        assert!(may_leave_a_rebase(&bp, &run));
        assert!(!failed_at_conflict_stage(&bp, &run));
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), "1");
        run.foreman_failed("no", "2");
        assert!(!may_leave_a_rebase(&bp, &run));
        // Marked done at its catch-up stage too; not at any other, and not
        // a run that completed on its own.
        let mut run = run_at_sync_base(&bp);
        run.mark_done(&bp, "2");
        assert!(may_leave_a_rebase(&bp, &run));
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), "1");
        run.mark_done(&bp, "2");
        assert!(!may_leave_a_rebase(&bp, &run));
        let mut run = run_at_sync_base(&bp);
        run.state = RunState::Completed;
        assert!(!may_leave_a_rebase(&bp, &run));
    }

    #[test]
    fn a_queued_item_waits_for_the_abort_a_mark_started() {
        let bp = Blueprint::builtin();
        let (_, items) = split_chain(2);
        // Item 1 is queued: it puts the worktree on its branch first, so it
        // waits while a job (an abort) runs there.
        assert!(matches!(items[0].state, RunState::Queued { .. }));
        assert!(queued_waits_on_jobs(&items[0], &bp, true));
        assert!(!queued_waits_on_jobs(&items[0], &bp, false));
        // A run that is not an item does not, unless at a catch-up stage.
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), "1");
        assert!(!queued_waits_on_jobs(&run, &bp, true));
    }

    #[test]
    fn a_catch_up_stage_cut_short_by_a_quit_has_its_rebase_aborted_on_load() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let dir = tempfile::tempdir().unwrap();
        // openOrchestra quit while sync_base ran: it may have kept a
        // conflict for resolve_conflicts, which never started.
        let lease = ::factory::lease_run(dir.path(), "r1").unwrap();
        let (live, parked) = adopt_run(dir.path(), "t".into(), run_at_sync_base(&bp), PathBuf::from("/wt"), "w1", lease, &bp, "2");
        assert!(parked && live.run.is_stalled(), "{:?}", live.run.state);
        assert!(rebase_left_on_load(&bp, &live.run));
        // Failed at the conflict stage, as before.
        let mut run = run_at_sync_base(&bp);
        run.foreman_done(&bp, Some(::factory::CONFLICT), BTreeMap::new(), "2");
        run.foreman_failed("no", "3");
        assert!(rebase_left_on_load(&bp, &run));
        // Not a conflict stage cut short: an interrupted resolve_conflicts
        // keeps its rebase for its Retry, and a catch-up stage with no
        // conflict route never keeps one.
        let mut run = run_at_sync_base(&bp);
        run.foreman_done(&bp, Some(::factory::CONFLICT), BTreeMap::new(), "2");
        run.stalled(StallCause::Interrupted, "3");
        assert!(!rebase_left_on_load(&bp, &run));
        let mut plain = bp.clone();
        plain.stages.get_mut("sync_base").unwrap().to.truncate(1);
        let mut run = run_at_sync_base(&plain);
        run.stalled(StallCause::Interrupted, "2");
        assert!(!rebase_left_on_load(&plain, &run));
        // Nor a catch-up stage parked for another reason.
        let mut run = run_at_sync_base(&bp);
        run.stalled(StallCause::Exited, "2");
        assert!(!rebase_left_on_load(&bp, &run));
    }

    /// R24: Retry after a failed resolve_conflicts meets the conflict
    /// again, at sync_base, so the conflict stage starts on a real one.
    #[test]
    fn retry_after_a_failed_resolve_conflicts_starts_on_a_fresh_conflict() {
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().to_string();
        git_in(repo, &["remote", "add", "origin", &url]);
        commit_file(repo, "b", "1", "b");
        git_in(repo, &["push", "-q", "origin", "main"]);
        // The branch changes `a` and `b` in one commit; main changes `a`.
        git_in(repo, &["switch", "-qc", "feat/x"]);
        std::fs::write(repo.join("b"), "branch").unwrap();
        git_in(repo, &["add", "b"]);
        commit_file(repo, "a", "branch", "branch a and b");
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "a", "main", "main a");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        let git = GitWorktrees::new(NoPromptRunner);
        let bp = ready_pr();
        let sync = || sync_base(&git, &net(), repo, "origin", "origin/main", None, None, true).unwrap().0;
        let synced = sync();
        assert_eq!(synced, Synced::Conflict { files: vec!["a".to_string()] });
        let mut run = run_at_sync_base(&bp);
        run.foreman_done(&bp, synced.outcome(), synced.outputs("origin/main"), "2");
        // The agent fails; the app aborts the rebase it left.
        run.apply_result(&bp, ::factory::StageResult::Fail { reason: "stuck".into() }, "3");
        assert!(may_leave_a_rebase(&bp, &run));
        assert_eq!(abort_left_rebase(&git, repo), Ok(true));
        // main moves on meanwhile, changing `b` too.
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "b", "main", "main b");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        // Retry: sync_base again, which conflicts again on today's base.
        let step = run.retry(&bp, Some("keep main's wording"), "4");
        assert_eq!(step, Step::Foreman { stage: "sync_base".into() });
        let synced = sync();
        assert_eq!(synced, Synced::Conflict { files: vec!["a".to_string(), "b".to_string()] });
        let step = run.foreman_done(&bp, synced.outcome(), synced.outputs("origin/main"), "5");
        assert_eq!(step, Step::Start { stage: "resolve_conflicts".into(), attempt: 2 });
        // A fresh input, from the new sync_base attempt; the rebase really
        // stopped; the note along.
        assert_eq!(run.attempts.iter().filter(|a| a.stage == "sync_base").count(), 2);
        let cur = run.current().unwrap();
        assert_eq!(
            cur.inputs["sync_base"],
            "base: origin/main\nfiles: [\n  \"a\",\n  \"b\"\n]\nrebase_in_progress: true"
        );
        assert_eq!(cur.inputs["note"], "keep main's wording");
        assert!(git.rebase_in_progress(repo).unwrap());
        assert_eq!(prepare_item_unless_rebasing(&git, repo, "feat/x", "main"), Ok(None));
        // The agent resolves both files and finishes the rebase.
        for f in ["a", "b"] {
            std::fs::write(repo.join(f), "both").unwrap();
        }
        git_in(repo, &["add", "a", "b"]);
        git_in(repo, &["-c", "core.editor=true", "rebase", "--continue"]);
        run.apply_result(&bp, ::factory::StageResult::Done {
            next: None,
            outputs: ["summary", "checks"].map(|k| (k.to_string(), serde_json::json!("ok"))).into(),
        }, "6");
        assert!(matches!(&run.state, RunState::Running { stage } if stage == "sync_base"));
        assert_eq!(sync(), Synced::UpToDate);
    }

    #[test]
    fn sync_base_fetch_past_its_deadline_fails_the_job() {
        let dir = temp_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        let head = git_in(repo, &["rev-parse", "HEAD"]);
        // A fetch that hangs is killed, so the job returns and lets
        // Restack go; nothing was rebased.
        let net = DeadlineRunner::with_command(Duration::from_secs(1), |_, _| hanging_command());
        let started = Instant::now();
        assert_eq!(
            sync_base(&git, &net, repo, "origin", "origin/main", None, None, false).map(|(s, _)| s),
            Err("the fetch did not finish within 1 s".to_string())
        );
        assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), head);
    }

    /// A repository on `main` with a bare `origin` it is pushed to.
    fn repo_with_origin() -> (tempfile::TempDir, tempfile::TempDir) {
        let dir = temp_repo();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        git_in(dir.path(), &["remote", "add", "origin", &remote.path().to_string_lossy()]);
        git_in(dir.path(), &["push", "-q", "origin", "main"]);
        (dir, remote)
    }

    /// An unattended run's git runs no program the repository configures:
    /// hooks (here `post-checkout`, `pre-push`) and an fsmonitor stay off.
    /// A guarded run's git keeps the user's hooks.
    #[cfg(unix)]
    #[test]
    fn a_hardened_job_runs_no_repo_configured_program() {
        use std::os::unix::fs::PermissionsExt;
        let (repo, _remote) = repo_with_origin();
        let dir = repo.path();
        let marks = tempfile::tempdir().unwrap();
        let plant = |name: &str| -> PathBuf {
            let script = dir.join(".git/hooks").join(name);
            let mark = marks.path().join(name);
            std::fs::create_dir_all(script.parent().unwrap()).unwrap();
            std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", mark.display())).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            mark
        };
        let checkout = plant("post-checkout");
        let pre_push = plant("pre-push");
        let fsmonitor = plant("fsmonitor");
        git_in(dir, &["config", "core.fsmonitor", &dir.join(".git/hooks/fsmonitor").to_string_lossy()]);
        let run = |runner: &DeadlineRunner, args: &[&str]| {
            let out = worktrees::CommandRunner::run(runner, Some(dir), "git", args).unwrap();
            assert_eq!(out.status, Some(0), "git {args:?}: {}", out.stderr);
        };
        let hardened = DeadlineRunner::network_only().hardened(true);
        run(&hardened, &["switch", "-q", "-c", "unattended"]);
        run(&hardened, &["status", "--porcelain"]);
        run(&hardened, &["push", "-q", "origin", "unattended"]);
        for mark in [&checkout, &pre_push, &fsmonitor] {
            assert!(!mark.exists(), "{} ran", mark.display());
        }
        // Control: the same hooks run for a guarded run's job.
        let guarded = DeadlineRunner::network_only();
        run(&guarded, &["switch", "-q", "-c", "guarded"]);
        run(&guarded, &["push", "-q", "origin", "guarded"]);
        assert!(checkout.exists() && pre_push.exists());
    }

    /// `gh` runs git itself (`gh pr create` checks the worktree with `git
    /// status`): a hardened job's gh hands its git the same config.
    #[cfg(unix)]
    #[test]
    fn a_hardened_jobs_gh_passes_the_hardening_to_its_git() {
        // The stand-in for gh prints the entry the hardening appended (at
        // the count it inherited), the count, and GIT_ASKPASS.
        let script = "n=$((${GIT_CONFIG_COUNT:-3} - 3)); eval \"k=\\${GIT_CONFIG_KEY_$n-}\"; printf '%s|%s|%s' \"$k\" \"${GIT_CONFIG_COUNT-unset}\" \"${GIT_ASKPASS-unset}\"";
        let run = |inherited: Option<&'static str>, hardened: bool| {
            let make = move |_: &str, _: &[&str]| {
                let mut cmd = std::process::Command::new("sh");
                cmd.args(["-c", script]).env_remove("GIT_ASKPASS");
                match inherited {
                    // A git config the environment already passes on.
                    Some(n) => cmd.env("GIT_CONFIG_COUNT", n).env("GIT_CONFIG_KEY_0", "user.name").env("GIT_CONFIG_VALUE_0", "x"),
                    None => cmd.env_remove("GIT_CONFIG_COUNT"),
                };
                cmd
            };
            let runner = DeadlineRunner::with_command(Duration::from_secs(5), make).hardened(hardened);
            worktrees::CommandRunner::run(&runner, None, "gh", &["pr", "create"]).unwrap().stdout
        };
        assert_eq!(run(None, true), "core.hooksPath|3|");
        // An inherited entry keeps its place; the hardening goes after it.
        assert_eq!(run(Some("1"), true), "core.hooksPath|4|");
        assert_eq!(run(None, false), "|unset|unset");
    }

    /// Real git, and a `program` that hangs: `gh`, or a push.
    fn hanging(program: &'static str, limit: Duration) -> DeadlineRunner {
        DeadlineRunner::with_command(limit, move |name, args| {
            let hangs = if program == "push" {
                name == "git" && args.first() == Some(&"push")
            } else {
                name == program
            };
            if hangs { hanging_command() } else { real_command(name, args) }
        })
    }

    #[test]
    fn a_push_past_its_deadline_fails_the_stage() {
        let (dir, _remote) = repo_with_origin();
        let repo = dir.path();
        commit_file(repo, "b", "2", "more");
        let net = hanging("push", Duration::from_secs(1));
        let started = Instant::now();
        // The push before the CI watch.
        assert_eq!(
            push_for_watch(&net, &net, repo, "main"),
            Err("the push did not finish within 1 s".to_string())
        );
        // create_pr's push.
        let req = forge::CreatePrRequest {
            branch: "main".into(),
            title: "t".into(),
            body: "b".into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        };
        assert_eq!(
            push_and_open(&net, &net, repo, &req, None),
            Err("the push did not finish within 1 s".to_string())
        );
        assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
        // Nothing reached the remote, so Retry has the whole push to do.
        assert_ne!(git_in(repo, &["rev-parse", "HEAD"]), git_in(repo, &["rev-parse", "origin/main"]));
        // The deadlines are the fixed ones: 300 s for a push, 60 s for the rest.
        let real = DeadlineRunner::new();
        assert_eq!(real.limit_for("git", &["push", "origin"]), Some(Duration::from_secs(300)));
        assert_eq!(real.limit_for("gh", &["pr", "list"]), Some(Duration::from_secs(60)));
        assert_eq!(real.limit_for("git", &["fetch"]), Some(Duration::from_secs(60)));
        // The factory jobs' runner bounds only the network: local git has none.
        let jobs = DeadlineRunner::network_only();
        assert_eq!(jobs.limit_for("git", &["push", "origin"]), Some(Duration::from_secs(300)));
        assert_eq!(jobs.limit_for("git", &["fetch", "origin"]), Some(Duration::from_secs(60)));
        assert_eq!(jobs.limit_for("git", &["ls-remote", "origin"]), Some(Duration::from_secs(60)));
        assert_eq!(jobs.limit_for("gh", &["pr", "view"]), Some(Duration::from_secs(60)));
        // A create or edit that uploads attachments gets a push's time.
        let attaching = ["pr", "create", "--head", "b", "--attach", "./.harness/proof/a.png#A"];
        assert_eq!(jobs.limit_for("gh", &attaching), Some(Duration::from_secs(300)));
        let editing = ["pr", "edit", "--body", "b", "--attach", "./a.png", "--", "u"];
        assert_eq!(jobs.limit_for("gh", &editing), Some(Duration::from_secs(300)));
        assert_eq!(jobs.limit_for("gh", &["pr", "create", "--head", "b"]), Some(Duration::from_secs(60)));
        assert_eq!(jobs.limit_for("gh", &["pr", "edit", "--body", "b", "--", "u"]), Some(Duration::from_secs(60)));
        for local in [&["rebase", "origin/main"][..], &["switch", "-q", "x"], &["merge", "--ff-only"], &["rebase", "--abort"]] {
            assert_eq!(jobs.limit_for("git", local), None, "{local:?}");
        }
    }

    /// Archived tasks' Restore asks origin with a read-only `ls-remote`
    /// (git's options first) and may fetch: both are bounded, its local git
    /// is not, and no git it runs can wait on a prompt.
    #[test]
    fn the_restore_runner_bounds_its_network_git_and_never_prompts() {
        let runner = DeadlineRunner::restore();
        let mut ls_remote: Vec<&str> = worktrees::READ_ONLY_HARDENING.to_vec();
        ls_remote.extend(["ls-remote", "--exit-code", "--heads", "origin", "--", "feat/x"]);
        assert_eq!(runner.limit_for("git", &ls_remote), Some(RESTACK_STEP_TIMEOUT));
        assert_eq!(runner.limit_for("git", &["fetch", "origin", "--", "feat/x"]), Some(RESTACK_STEP_TIMEOUT));
        let mut rev_parse: Vec<&str> = worktrees::READ_ONLY_HARDENING.to_vec();
        rev_parse.extend(["rev-parse", "--verify", "--quiet", "refs/heads/feat/x"]);
        assert_eq!(runner.limit_for("git", &rev_parse), None);
        assert_eq!(runner.limit_for("git", &["worktree", "add", "--", "/wt", "feat/x"]), None);
        assert_eq!(runner.limit_for("git", &["-c", "x.y=fetch", "status"]), None);
        let cmd = (runner.make)("git", &["fetch"]);
        let env: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(env.get("GIT_TERMINAL_PROMPT").map(String::as_str), Some("0"));
        assert_eq!(env.get("GIT_ASKPASS").map(String::as_str), Some(""));
    }

    /// A stand-in for gh: answers `--version`, `pr list` (no PR), `pr
    /// create` (noting its arguments and the body file it was handed, in
    /// `$LOG`) and `pr view`.
    #[cfg(unix)]
    const FAKE_GH: &str = r#"case "$1 $2" in
  "--version "*) echo "gh version 2.106.0" ;;
  "pr list") echo "[]" ;;
  "pr create") echo "$*" >> "$LOG"; cat .harness/pr-body.md >> "$LOG" ;
    echo https://github.com/o/r/pull/5 ;;
  "pr view") echo '{"number":5,"state":"OPEN","isDraft":true,"title":"t","url":"https://github.com/o/r/pull/5"}' ;;
  *) exit 1 ;;
esac"#;

    #[cfg(unix)]
    #[test]
    fn the_pr_job_hands_gh_the_body_in_a_file() {
        let (dir, _remote) = repo_with_origin();
        let repo = dir.path();
        commit_file(repo, "b", "2", "more");
        let logs = tempfile::tempdir().unwrap();
        let log = logs.path().join("gh.log");
        let log_for_gh = log.clone();
        let net = DeadlineRunner::with_command(Duration::from_secs(60), move |name, args| {
            if name != "gh" {
                return real_command(name, args);
            }
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", FAKE_GH, "gh"]).args(args).env("LOG", &log_for_gh);
            cmd
        });
        let req = forge::CreatePrRequest {
            branch: "main".into(),
            title: "t".into(),
            body: "A long body.".into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        };
        let done = push_and_open(&net, &net, repo, &req, None).unwrap();
        assert_eq!(done.url, "https://github.com/o/r/pull/5");
        // gh got the body as `.harness/pr-body.md`, which is gone after.
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "pr create --head main --title t --body-file .harness/pr-body.md --draft\nA long body."
        );
        assert!(!repo.join(PR_BODY_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_local_git_command_is_not_killed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_repo();
        let repo = dir.path();
        git_in(repo, &["switch", "-qc", "feat/x"]);
        commit_file(repo, "b", "1", "work");
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "c", "1", "main moved");
        git_in(repo, &["switch", "-q", "feat/x"]);
        // A rebase held up longer than the runner's deadline by a hook.
        let hook = repo.join(".git/hooks/pre-rebase");
        std::fs::write(&hook, "#!/bin/sh\nsleep 3\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut slow = DeadlineRunner::with_command(Duration::from_secs(1), real_command);
        slow.network_only = true;
        let out = worktrees::CommandRunner::run(&slow, Some(repo), "git", &["rebase", "main"]).unwrap();
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        assert!(is_ancestor(repo, "main", "feat/x"));
        assert_eq!(slow.timed_out(), None);
        // The same runner still kills a hung fetch at its deadline.
        let mut hung = DeadlineRunner::with_command(Duration::from_secs(1), |_, _| hanging_command());
        hung.network_only = true;
        assert!(worktrees::CommandRunner::run(&hung, Some(repo), "git", &["fetch"]).is_err());
    }

    #[test]
    fn a_gh_call_past_its_deadline_fails_the_stage() {
        let (dir, remote) = repo_with_origin();
        let repo = dir.path();
        commit_file(repo, "b", "2", "more");
        let net = hanging("gh", Duration::from_secs(1));
        let req = forge::CreatePrRequest {
            branch: "main".into(),
            title: "t".into(),
            body: "b".into(),
            base: None,
            draft: true,
            attach: Vec::new(),
        };
        let started = Instant::now();
        // The push goes through; the gh call after it is killed.
        assert_eq!(
            push_and_open(&net, &net, repo, &req, None),
            Err("checking the GitHub CLI did not finish within 1 s".to_string())
        );
        assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
        assert_eq!(git_in(remote.path(), &["rev-parse", "main"]), git_in(repo, &["rev-parse", "HEAD"]));
    }

    #[test]
    fn worktree_jobs_are_counted_per_task() {
        let mut jobs = WorktreeJobs::default();
        assert!(!jobs.busy("t1"));
        // A Stop and Retry start a second preparation before the first
        // returns: the task stays busy until both have.
        jobs.begin("t1");
        jobs.begin("t1");
        jobs.begin("t2");
        jobs.end("t1");
        assert!(jobs.busy("t1"));
        jobs.end("t1");
        assert!(!jobs.busy("t1"));
        assert!(jobs.busy("t2"));
        // An end with nothing in flight changes nothing.
        jobs.end("t1");
        assert!(!jobs.busy("t1"));
    }

    #[test]
    fn a_push_in_flight_keeps_the_next_item_waiting() {
        // Item 1 marked done while its push is out: item 2 is queued, but
        // the push reads the worktree's HEAD, so item 2 waits until it
        // returns.
        let bp = Blueprint::builtin();
        let (_, mut items) = split_chain(2);
        let task = items[0].task_id.clone();
        let mut jobs = WorktreeJobs::default();
        jobs.begin(&task); // the push, as `push_and_open_pr` starts it
        assert_eq!(items[0].mark_done(&bp, "2"), Step::Finish);
        assert!(::factory::chain_advance(&mut items, "idea", 1, "3").is_some());
        assert!(matches!(items[1].state, RunState::Queued { .. }));
        assert!(queued_waits_on_jobs(&items[1], &bp, jobs.busy(&task)));
        jobs.end(&task); // the push returned
        assert!(!queued_waits_on_jobs(&items[1], &bp, jobs.busy(&task)));
    }

    #[test]
    fn sync_base_leaves_a_published_branch_alone() {
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().to_string();
        git_in(repo, &["remote", "add", "origin", &url]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        let git = GitWorktrees::new(NoPromptRunner);
        // A task branch already pushed, and main moved on since.
        git_in(repo, &["switch", "-qc", "feat/x"]);
        commit_file(repo, "b", "1", "work");
        git_in(repo, &["push", "-q", "origin", "feat/x"]);
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "c", "1", "elsewhere");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x"]);
        let head = git_in(repo, &["rev-parse", "HEAD"]);
        let synced = sync_base(&git, &net(), repo, "origin", "origin/main", Some("feat/x"), None, false).map(|(s, _)| s);
        assert_eq!(synced, Ok(Synced::Published("origin".into())));
        // Its published commits are not rewritten.
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), head);
        let outputs = Synced::Published("origin".into()).outputs("origin/main");
        assert_eq!(outputs["rebased"], serde_json::json!(false));
        assert_eq!(outputs["base"], serde_json::json!("origin/main"));
        assert_eq!(
            outputs["note"],
            serde_json::json!("the branch is already on origin; not rebased")
        );
        assert!(!Synced::Rebased.outputs("x").contains_key("note"));
        assert_eq!(Synced::Rebased.outputs("x")["rebased"], serde_json::json!(true));
        // A task branch not pushed yet still catches up ...
        git_in(repo, &["switch", "-qc", "feat/y"]);
        git_in(repo, &["reset", "-q", "--hard", &head]);
        assert_eq!(
            sync_base(&git, &net(), repo, "origin", "origin/main", Some("feat/y"), None, false).map(|(s, _)| s),
            Ok(Synced::Rebased)
        );
        // ... and so does an item's branch before its PR is open
        // ([`sync_published`]), pushed or not.
        git_in(repo, &["switch", "-q", "feat/x"]);
        assert_eq!(sync_base(&git, &net(), repo, "origin", "origin/main", None, None, false).map(|(s, _)| s), Ok(Synced::Rebased));
    }

    #[test]
    fn an_items_open_pr_branch_is_not_rewritten_by_a_reverify() {
        use ::factory::StageResult;
        let bp = ready_pr();
        // Item 1 of a split idea, its PR open.
        let mut run = verified_at_handoff(UI_VERIFY, Some("c1"), "1");
        run.item = Some(1);
        run.parent = Some("idea".into());
        assert_eq!(sync_published(&run, &bp, "feat/x").as_deref(), Some("feat/x-1"));
        // Before its PR is open an item's branch catches up; a task branch
        // is left alone whenever it is on the remote.
        let mut first = run.clone();
        first.attempts.retain(|a| a.stage != "create_pr");
        assert_eq!(sync_published(&first, &bp, "feat/x"), None);
        first.item = None;
        assert_eq!(sync_published(&first, &bp, "feat/x").as_deref(), Some("feat/x"));
        // Its branch is on the remote, and main moved after its first sync.
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        git_in(repo, &["remote", "add", "origin", &remote.path().to_string_lossy()]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-qc", "feat/x-1"]);
        commit_file(repo, "b", "1", "item 1");
        git_in(repo, &["push", "-q", "origin", "feat/x-1"]);
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, "c", "1", "elsewhere");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/x-1"]);
        let head = git_in(repo, &["rev-parse", "HEAD"]);
        // A change after verify: the handoff verifies again.
        let step = reverify_or_hold(&mut run, &bp, "9").unwrap();
        assert!(matches!(step, Step::Start { ref stage, .. } if stage == "verify"), "{step:?}");
        let mut verified: BTreeMap<String, serde_json::Value> = UI_VERIFY
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
            .collect();
        verified.insert("problems".into(), serde_json::json!([]));
        verified.insert("gotchas".into(), serde_json::json!([]));
        let step = run.apply_result(&bp, StageResult::Done { next: Some("sync_base".into()), outputs: verified }, "10");
        assert_eq!(step, Step::Foreman { stage: "sync_base".into() });
        // The lap's sync_base leaves the pushed branch as it is.
        let git = GitWorktrees::new(NoPromptRunner);
        let published = sync_published(&run, &bp, "feat/x");
        let cut = sync_cut(run.item, run.cut_from.as_deref(), "origin/main");
        let (synced, at) = sync_base(&git, &net(), repo, "origin", "origin/main", published.as_deref(), cut, true).unwrap();
        assert_eq!(synced, Synced::Published("origin".into()));
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(synced_cut(&git, repo, run.cut_from.as_deref(), &synced, at), None);
        // So the lap goes on to the PR, its CI, and the handoff.
        let step = run.foreman_done(&bp, synced.outcome(), synced.outputs("origin/main"), "11");
        assert_eq!(step, Step::Foreman { stage: "create_pr".into() });
        let step = run.foreman_done(&bp, None, pr_outputs(Some(PR_URL), false), "12");
        assert_eq!(step, Step::Foreman { stage: "monitor_ci".into() });
        let green = BTreeMap::from([("commit".to_string(), serde_json::json!(head))]);
        let step = run.foreman_done(&bp, Some("green"), green, "13");
        assert_eq!(step, Step::Foreman { stage: "handoff".into() });
    }

    /// A forge for Restack: the PRs in `merged` read as merged (with the
    /// head they merged at), every other as open (or, `down`, none can be
    /// read); each base edit is recorded. `on_read` runs once, at the first
    /// read, which comes after Restack's fetch.
    #[derive(Default)]
    struct RestackForge {
        merged: Vec<(String, String)>,
        down: bool,
        on_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
        edits: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl Forge for RestackForge {
        fn available(&self) -> bool {
            true
        }

        fn pr_for_branch(&self, _: &Path, _: &str) -> Result<Option<forge::PrInfo>, forge::ForgeError> {
            panic!("Restack reads PRs by URL")
        }

        fn checks_for_branch(&self, _: &Path, _: &str) -> Result<Vec<forge::CheckRun>, forge::ForgeError> {
            Ok(Vec::new())
        }

        fn create_pr(&self, _: &Path, _: &forge::CreatePrRequest) -> Result<forge::PrInfo, forge::ForgeError> {
            panic!("Restack opens no PR")
        }

        fn pr_head_checks(&self, _: &Path, url: &str) -> Result<Option<forge::HeadChecks>, forge::ForgeError> {
            if let Some(hook) = self.on_read.lock().unwrap().take() {
                hook();
            }
            if self.down {
                return Err(forge::ForgeError::Unavailable);
            }
            let merged = self.merged.iter().find(|(u, _)| u == url);
            // The base it was last pointed at, if any.
            let edits = self.edits.lock().unwrap();
            let base = edits.iter().rev().find(|(u, _)| u == url).map(|(_, b)| b.clone());
            Ok(Some(forge::HeadChecks {
                head: merged.map(|(_, h)| h.clone()).unwrap_or_default(),
                base: base.unwrap_or_default(),
                state: if merged.is_some() {
                    forge::PrState::Merged
                } else {
                    forge::PrState::Open
                },
                mergeable: None,
                checks: Vec::new(),
            }))
        }

        fn edit_pr_base(&self, _: &Path, url: &str, base: &str) -> Result<(), forge::ForgeError> {
            self.edits.lock().unwrap().push((url.to_string(), base.to_string()));
            Ok(())
        }
    }

    const PR: &str = "https://github.com/o/r/pull/";

    /// A repository with a bare `origin` holding `main`, the task branch
    /// `feat/big` (a plan commit) and items 1 to 3 stacked on it, each
    /// pushed: item 1 writes `x` twice (`1a`, then `1`), item 2 rewrites it
    /// to `2`, item 3 adds `three`. The worktree is left on item 3's branch.
    fn stacked_repo() -> (tempfile::TempDir, tempfile::TempDir) {
        let dir = temp_repo();
        let repo = dir.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().to_string();
        git_in(repo, &["remote", "add", "origin", &url]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-qc", "feat/big"]);
        commit_file(repo, "plan.md", "plan", "plan");
        git_in(repo, &["switch", "-qc", "feat/big-1"]);
        commit_file(repo, "x", "1a", "item 1, first go");
        commit_file(repo, "x", "1", "item 1");
        git_in(repo, &["switch", "-qc", "feat/big-2"]);
        commit_file(repo, "x", "2", "item 2");
        git_in(repo, &["switch", "-qc", "feat/big-3"]);
        commit_file(repo, "three", "3", "item 3");
        for k in 1..=3 {
            git_in(repo, &["push", "-q", "origin", &format!("feat/big-{k}")]);
        }
        (dir, remote)
    }

    /// `branch`'s commit in `repo` (a bare remote too).
    fn branch_tip(repo: &Path, branch: &str) -> String {
        git_in(repo, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    /// Each item's cut point (R29), as the app keeps it in the item's run.
    type Cuts = BTreeMap<u32, String>;

    /// The cut points of `stacked_repo`'s items, read as it leaves them:
    /// each item was cut from the head of the branch below it (item 1 from
    /// the task branch).
    fn stack_cuts(repo: &Path) -> Cuts {
        (1..=3).map(|k| (k, branch_tip(repo, &item_source("feat/big", k)))).collect()
    }

    /// Items 1 to `n`, each with its PR and its cut point in `cuts`.
    fn items_cut(n: u32, cuts: &Cuts) -> Vec<RestackItem> {
        (1..=n)
            .map(|k| RestackItem {
                k,
                pr_url: Some(format!("{PR}{k}")),
                cut_from: cuts.get(&k).cloned(),
            })
            .collect()
    }

    /// [`restack`] items 1 to `n` of `feat/big` from `cuts`, keeping the
    /// cut points it notes in `cuts` after, as the app saves them.
    fn restack_kept<R: worktrees::CommandRunner>(
        git: &GitWorktrees<R>,
        net: &DeadlineRunner,
        forge: &impl Forge,
        repo: &Path,
        cuts: &mut Cuts,
        n: u32,
    ) -> Result<Restacked, String> {
        let done = restack(git, net, forge, repo, "feat/big", &items_cut(n, cuts));
        if let Ok(done) = &done {
            cuts.extend(done.cut.iter().cloned());
        }
        done
    }

    /// `main` moves on with a commit of its own, pushed.
    fn main_moves_on(repo: &Path, file: &str) {
        let back = git_in(repo, &["branch", "--show-current"]);
        git_in(repo, &["switch", "-q", "main"]);
        commit_file(repo, file, "1", "elsewhere");
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", &back]);
    }

    /// Commit `file` to `branch` on the bare `origin` from a clone of its
    /// own (a review's suggestion, a push from another machine); the new
    /// commit.
    fn push_from_elsewhere(origin: &Path, branch: &str, file: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let url = origin.to_string_lossy().to_string();
        git_in(dir.path(), &["clone", "-q", &url, "c"]);
        let clone = dir.path().join("c");
        git_in(&clone, &["config", "user.name", "o"]);
        git_in(&clone, &["config", "user.email", "o@o"]);
        git_in(&clone, &["config", "commit.gpgsign", "false"]);
        git_in(&clone, &["switch", "-q", branch]);
        commit_file(&clone, file, "theirs", "from elsewhere");
        git_in(&clone, &["push", "-q", "origin", branch]);
        git_in(&clone, &["rev-parse", "HEAD"])
    }

    fn no_rebase_left(repo: &Path) -> bool {
        let git_dir = repo.join(".git");
        !git_dir.join("rebase-merge").exists() && !git_dir.join("rebase-apply").exists()
    }

    #[test]
    fn restack_stops_clean_at_a_conflict() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // main moves on, and item 1 gains a commit that rewrites `x`, which
        // item 2 changed too.
        main_moves_on(repo, "c");
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "x", "1b", "item 1 again");
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
        let forge = RestackForge::default();
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        // Item 1 went onto the new main and was pushed; item 2 stopped at
        // its conflict, with the files named.
        assert_eq!((done.rebased, done.pushed, done.retargeted), (vec![1], vec![1], vec![]));
        assert_eq!(
            done.stopped,
            Some((2, "the branch conflicts with feat/big-1: x; resolve it and Retry".to_string()))
        );
        assert!(is_ancestor(repo, "origin/main", "feat/big-1"));
        assert_eq!(branch_tip(origin, "feat/big-1"), branch_tip(repo, "feat/big-1"));
        // Nothing from the conflict up was touched, here or on the remote.
        assert_eq!(branch_tip(repo, "feat/big-2"), two);
        assert_eq!(branch_tip(repo, "feat/big-3"), three);
        assert_eq!(branch_tip(origin, "feat/big-2"), two);
        assert_eq!(branch_tip(origin, "feat/big-3"), three);
        // The worktree is back on the branch it was on, clean, with no
        // rebase left in progress.
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-3");
        assert!(git.is_clean(repo).unwrap());
        assert!(no_rebase_left(repo));
        assert!(forge.edits.lock().unwrap().is_empty());
        // A worktree with changes is not restacked at all.
        std::fs::write(repo.join("three"), "changed").unwrap();
        let refused = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3);
        assert_eq!(refused.err().as_deref(), Some(DIRTY_TREE_NOTE));
        assert_eq!(branch_tip(repo, "feat/big-1"), branch_tip(origin, "feat/big-1"));
    }

    #[test]
    fn restack_moves_the_item_above_a_merged_pr_onto_the_default_branch() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // Item 1's PR merged as one squashed commit on main: its plan and
        // its `x`, which its own two commits wrote in turn.
        let one = branch_tip(repo, "feat/big-1");
        git_in(repo, &["switch", "-q", "main"]);
        std::fs::write(repo.join("plan.md"), "plan").unwrap();
        std::fs::write(repo.join("x"), "1").unwrap();
        git_in(repo, &["add", "plan.md", "x"]);
        git_in(repo, &["commit", "-qm", "item 1 (#1)"]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        let forge = RestackForge {
            merged: vec![(format!("{PR}1"), one.clone())],
            ..Default::default()
        };
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        // No conflict: only item 2's own commit was replayed onto main.
        assert_eq!(done.stopped, None);
        assert_eq!((done.rebased.clone(), done.retargeted.clone()), (vec![2, 3], vec![2]));
        assert_eq!(done.pushed, [2, 3]);
        // The merged item is left alone; item 2 is on main, its PR based
        // there; item 3 is on item 2 again; both are pushed.
        assert_eq!(branch_tip(repo, "feat/big-1"), one);
        assert!(is_ancestor(repo, "origin/main", "feat/big-2"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "origin/main..feat/big-2"]), "1");
        assert_eq!(git_in(repo, &["show", "feat/big-2:x"]), "2");
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert_eq!(*forge.edits.lock().unwrap(), [(format!("{PR}2"), "main".to_string())]);
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-2");
        assert_eq!(done.based, [(format!("{PR}2"), "main".to_string())]);
        // Run again, nothing changed: nothing moves, and item 2's PR, on
        // main already, is not pointed there again.
        let again = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(again, Restacked::default());
        assert_eq!(forge.edits.lock().unwrap().len(), 1);
        assert_eq!(restack_note("Big", &Ok(again)).0, "Restack: the stack is already up to date");
        // With the PRs' states unknown, nothing moves: a merged one taken
        // for open would be rebased, and the item above left on it.
        main_moves_on(repo, "d");
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
        let down = RestackForge {
            down: true,
            ..Default::default()
        };
        assert_eq!(
            restack_kept(&git, &net(), &down, repo, &mut cuts, 3),
            Err("could not read the PR of item 1: the GitHub CLI (gh) is not installed or not signed in".to_string())
        );
        assert_eq!((branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3")), (two, three));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-3");
    }

    #[test]
    fn restack_stops_at_a_lease_the_remote_refuses() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        main_moves_on(repo, "c");
        let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
        // Someone pushes to item 1 after Restack fetched (the PR reads come
        // after the fetch).
        let theirs = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let (seen, at) = (theirs.clone(), origin.to_path_buf());
        let forge = RestackForge {
            on_read: std::sync::Mutex::new(Some(Box::new(move || {
                *seen.lock().unwrap() = push_from_elsewhere(&at, "feat/big-1", "late");
            }))),
            ..Default::default()
        };
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        let (k, note) = done.stopped.clone().unwrap();
        assert_eq!(k, 1);
        assert!(
            note.starts_with(
                "item 1's branch changed on the remote while Restack ran; it is rebased here but not pushed: "
            ),
            "{note}"
        );
        assert!(note.contains("stale info"), "git's own words: {note}");
        assert_eq!((done.rebased, done.pushed), (vec![1], vec![]));
        // The remote keeps the new commit; nothing above item 1 moved.
        assert_eq!(branch_tip(origin, "feat/big-1"), *theirs.lock().unwrap());
        assert_eq!((branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3")), (two.clone(), three.clone()));
        assert_eq!((branch_tip(origin, "feat/big-2"), branch_tip(origin, "feat/big-3")), (two, three));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-3");
        assert!(no_rebase_left(repo) && git.is_clean(repo).unwrap());
        // The next Restack sees the new commit only on the remote: it stops
        // at item 1 before anything, until it is brought in.
        let again = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3)
            .unwrap();
        assert_eq!(again.stopped, Some((1, remote_only_note(1))));
        assert_eq!(branch_tip(origin, "feat/big-1"), *theirs.lock().unwrap());
    }

    #[test]
    fn restack_leases_the_commit_it_examined_not_the_tracking_ref() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        main_moves_on(repo, "c");
        let examined = branch_tip(origin, "feat/big-1");
        // Another worktree of the same repository, whose fetches move the
        // remote-tracking refs every worktree shares.
        let other_dir = tempfile::tempdir().unwrap();
        let other = other_dir.path().join("other");
        let other_arg = other.to_string_lossy().to_string();
        git_in(repo, &["worktree", "add", "-q", "--detach", &other_arg, "main"]);
        // Between Restack's check of item 1 and its push, someone pushes to
        // item 1, and that worktree fetches it (an IDE's autofetch, say).
        let theirs = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let (seen, at) = (theirs.clone(), origin.to_path_buf());
        let once = std::sync::atomic::AtomicBool::new(true);
        let net = DeadlineRunner::with_command(RESTACK_STEP_TIMEOUT, move |program, args| {
            if args.first() == Some(&"push") && once.swap(false, std::sync::atomic::Ordering::SeqCst) {
                *seen.lock().unwrap() = push_from_elsewhere(&at, "feat/big-1", "late");
                git_in(&other, &["fetch", "-q", "origin"]);
            }
            real_command(program, args)
        });
        let done = restack_kept(&git, &net, &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        let theirs = theirs.lock().unwrap().clone();
        assert_ne!(theirs, examined);
        // The lease was the commit Restack examined, so the push is refused
        // and the commit it never saw stays on the remote.
        assert_eq!(branch_tip(origin, "feat/big-1"), theirs, "their commit was pushed over");
        let (k, note) = done.stopped.clone().expect("the push must be refused");
        assert_eq!(k, 1);
        assert!(note.contains("stale info"), "git's own words: {note}");
        assert_eq!(done.pushed, Vec::<u32>::new());
        // The fetch elsewhere had brought their commit in here too.
        assert_eq!(git_in(repo, &["rev-parse", "refs/remotes/origin/feat/big-1"]), theirs);
    }

    #[test]
    fn restack_never_pushes_over_commits_only_on_the_remote() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        main_moves_on(repo, "c");
        // A review's "Commit suggestion" on item 2, before Restack runs,
        // while item 2 has a commit of its own here: the two diverged (a
        // branch only behind its remote is brought up to it instead).
        let theirs = push_from_elsewhere(origin, "feat/big-2", "suggested");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        commit_file(repo, "mine", "2b", "item 2, here only");
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let three = branch_tip(repo, "feat/big-3");
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3)
            .unwrap();
        assert_eq!(
            done.stopped,
            Some((
                2,
                "item 2's branch has commits on the remote that aren't here; bring them in and Restack".to_string()
            ))
        );
        // Item 1 went on; item 2 and up were left alone, the remote's commit
        // kept.
        assert_eq!(done.pushed, [1]);
        assert_eq!(branch_tip(origin, "feat/big-2"), theirs);
        assert_eq!(branch_tip(repo, "feat/big-3"), three);
        assert_eq!(branch_tip(origin, "feat/big-3"), three);
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-3");
    }

    #[test]
    fn restack_moves_the_item_above_onto_a_change_made_on_the_remote() {
        // The worktree on item 2 (brought up by a fast-forward merge) or on
        // item 3 (item 2's ref is moved, the worktree left alone).
        for home in ["feat/big-2", "feat/big-3"] {
            restack_brings_in_the_remotes_change_to_item_2(home);
        }
    }

    fn restack_brings_in_the_remotes_change_to_item_2(home: &str) {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // A commit lands on item 2's branch on GitHub (a suggestion
        // committed in review); here item 2 is only behind it.
        let theirs = push_from_elsewhere(origin, "feat/big-2", "suggested");
        git_in(repo, &["switch", "-q", home]);
        let one = branch_tip(repo, "feat/big-1");
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3)
            .unwrap();
        assert_eq!(done.stopped, None);
        // Item 2 now holds the remote's commit, and is not pushed: it is
        // equal to its remote. Item 3 was moved onto it and pushed.
        assert_eq!((done.rebased, done.pushed), (vec![3], vec![3]));
        assert_eq!(branch_tip(repo, "feat/big-2"), theirs);
        assert_eq!(branch_tip(origin, "feat/big-2"), theirs);
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert_eq!(git_in(repo, &["show", "feat/big-3:three"]), "3");
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        // Item 1 was left as it was.
        assert_eq!(branch_tip(repo, "feat/big-1"), one);
        assert_eq!(branch_tip(origin, "feat/big-1"), one);
        // The worktree is home, at that branch's new tip, clean.
        assert_eq!(git.current_branch(repo).unwrap(), home, "{home}");
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), branch_tip(repo, home), "{home}");
        assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo), "{home}");
    }

    #[test]
    fn restack_pushes_a_branch_rebased_here_but_not_pushed() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // Item 1 was rebased onto the new main here, and its push never
        // went through: the rebase is up to date, but the remote is not.
        main_moves_on(repo, "c");
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        git_in(repo, &["rebase", "-q", "origin/main"]);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 1)
            .unwrap();
        assert_eq!(done.stopped, None);
        assert_eq!((done.rebased, done.pushed), (vec![], vec![1]));
        assert_eq!(branch_tip(origin, "feat/big-1"), branch_tip(repo, "feat/big-1"));
        assert_eq!(
            restack_note("Big", &Ok(Restacked { pushed: vec![1], ..Default::default() })).0,
            "Restack: pushed item 1"
        );
    }

    /// The network runner of the Restack tests: real git and gh, with the
    /// production deadline.
    fn net() -> DeadlineRunner {
        DeadlineRunner::new()
    }

    /// Set to make [`a_command_that_hangs`] hang.
    const HANG: &str = "OO_TEST_HANG";

    /// Not a test: the command that hangs for the deadline tests, this test
    /// binary run again on this one test with [`HANG`] set. It sleeps far
    /// past any test deadline.
    #[test]
    #[ignore = "the deadline tests run it; it does nothing on its own"]
    fn a_command_that_hangs() {
        if std::env::var_os(HANG).is_some() {
            std::thread::sleep(Duration::from_secs(120));
        }
    }

    /// A command that hangs, on every platform: this test binary running
    /// [`a_command_that_hangs`].
    fn hanging_command() -> std::process::Command {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--ignored", "--exact", "workspace::factory::tests::a_command_that_hangs"])
            .env(HANG, "1");
        cmd
    }

    /// Real git and gh, with prompts off, as [`DeadlineRunner::new`]'s.
    fn real_command(program: &str, args: &[&str]) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    #[test]
    fn a_command_past_its_deadline_is_killed() {
        let runner = DeadlineRunner::with_command(Duration::from_secs(1), |_, _| hanging_command());
        let started = Instant::now();
        let out = worktrees::CommandRunner::run(&runner, None, "git", &["fetch"]);
        let err = out.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(err.to_string(), "`git` did not finish within 1 s and was stopped");
        // Killed at the deadline, not waited out.
        assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
        assert_eq!(runner.timed_out(), Some(Duration::from_secs(1)));
        assert_eq!(runner.timed_out(), None, "asked once per failure");
        // A command that finishes is run as it is, its output whole.
        let runner = DeadlineRunner::with_command(Duration::from_secs(60), real_command);
        let out = worktrees::CommandRunner::run(&runner, None, "git", &["--version"]).unwrap();
        assert_eq!(out.status, Some(0));
        assert!(out.stdout.starts_with("git version"), "{}", out.stdout);
        assert_eq!(runner.timed_out(), None);
        // A push is given longer than the rest: a pre-push hook may run the
        // tests.
        let runner = DeadlineRunner::new();
        assert_eq!(runner.limit_for("git", &["push", "--force-with-lease"]), Some(RESTACK_PUSH_TIMEOUT));
        assert_eq!(runner.limit_for("git", &["fetch", "--", "origin"]), Some(RESTACK_STEP_TIMEOUT));
        assert_eq!(runner.limit_for("gh", &["pr", "edit"]), Some(RESTACK_STEP_TIMEOUT));
        assert_eq!((RESTACK_STEP_TIMEOUT.as_secs(), RESTACK_PUSH_TIMEOUT.as_secs()), (60, 300));
    }

    #[cfg(unix)]
    #[test]
    fn a_kill_at_the_deadline_takes_what_the_command_started() {
        // A command whose child (a hook, say) sleeps on after it, saying its
        // pid in a file.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        let runner = DeadlineRunner::with_command(Duration::from_secs(1), move |_, _| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &script]);
            cmd
        });
        let out = worktrees::CommandRunner::run(&runner, None, "git", &["push"]);
        assert_eq!(out.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        let sleeper: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let start = Instant::now();
        while os_compat::process::is_alive(sleeper) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!os_compat::process::is_alive(sleeper), "the child outlived the kill");
    }

    #[test]
    fn restack_stops_at_a_push_past_its_deadline_and_goes_home() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        main_moves_on(repo, "c");
        let before = branch_tip(origin, "feat/big-1");
        let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
        // The push hangs; the fetch is real, given time enough on any
        // machine.
        let net = DeadlineRunner::with_command(Duration::from_secs(5), |program, args| {
            if args.first() == Some(&"push") {
                hanging_command()
            } else {
                real_command(program, args)
            }
        });
        let started = Instant::now();
        let done = restack_kept(&git, &net, &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
        // Stopped at item 1, its push named; it was rebased here, not
        // pushed; nothing above it moved; the worktree is back home.
        assert_eq!(done.stopped, Some((1, "the push did not finish within 5 s".to_string())));
        assert_eq!((done.rebased.clone(), done.pushed.clone()), (vec![1], vec![]));
        assert_eq!(branch_tip(origin, "feat/big-1"), before);
        assert_eq!((branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3")), (two, three));
        assert_eq!(git.current_branch(repo).unwrap(), "feat/big-3");
        assert!(no_rebase_left(repo) && git.is_clean(repo).unwrap());
        // Only once it returned is the task let go, with a note naming the
        // step and the item, and what was done before it.
        let mut restacking = std::collections::HashSet::from(["t1".to_string(), "t2".to_string()]);
        assert_eq!(
            restack_ended(&mut restacking, "t1", "Big", &Ok(done)),
            (
                "‘Big’: Restack rebased item 1, then stopped at item 1: the push did not finish within 5 s"
                    .to_string(),
                true
            )
        );
        assert_eq!(restacking, std::collections::HashSet::from(["t2".to_string()]));
        // A fetch past its deadline stops it before anything moves.
        let net = DeadlineRunner::with_command(Duration::from_secs(1), |_, _| hanging_command());
        assert_eq!(
            restack_kept(&git, &net, &RestackForge::default(), repo, &mut cuts, 3),
            Err("the fetch did not finish within 1 s".to_string())
        );
        // A kill from before the fetch (a forge's `gh --version` probe) is
        // not taken for a later failure's cause.
        let net = DeadlineRunner::with_command(Duration::from_secs(60), real_command);
        *net.killed.lock().unwrap() = Some(Duration::from_secs(60));
        let down = RestackForge {
            down: true,
            ..Default::default()
        };
        assert_eq!(
            restack_kept(&git, &net, &down, repo, &mut cuts, 3),
            Err("could not read the PR of item 1: the GitHub CLI (gh) is not installed or not signed in".to_string())
        );
    }

    /// Item 1's PR squash-merged into main as one commit (its plan and its
    /// `x`), pushed; the forge that says so, with the head it merged at.
    fn squash_item_1(repo: &Path) -> RestackForge {
        let one = branch_tip(repo, "feat/big-1");
        let back = git_in(repo, &["branch", "--show-current"]);
        git_in(repo, &["switch", "-q", "main"]);
        std::fs::write(repo.join("plan.md"), "plan").unwrap();
        std::fs::write(repo.join("x"), "1").unwrap();
        git_in(repo, &["add", "plan.md", "x"]);
        git_in(repo, &["commit", "-qm", "item 1 (#1)"]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", &back]);
        RestackForge {
            merged: vec![(format!("{PR}1"), one)],
            ..Default::default()
        }
    }

    /// A network runner whose first push of `branch` fails (git refuses an
    /// unknown command); everything else is real.
    fn failing_push_of(branch: &str) -> DeadlineRunner {
        let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        let once = std::sync::atomic::AtomicBool::new(true);
        DeadlineRunner::with_command(RESTACK_STEP_TIMEOUT, move |program, args| {
            let fail = args.first() == Some(&"push")
                && args.contains(&refspec.as_str())
                && once.swap(false, std::sync::atomic::Ordering::SeqCst);
            if fail {
                real_command("git", &["no-such-push"])
            } else {
                real_command(program, args)
            }
        })
    }

    #[test]
    fn restack_repairs_an_item_whose_push_failed_above_a_squash_merge() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let forge = squash_item_1(repo);
        // Item 2 is rebased onto main, from item 1's merged head, and its
        // push fails.
        let failing = failing_push_of("feat/big-2");
        let done = restack_kept(&git, &failing, &forge, repo, &mut cuts, 3).unwrap();
        let (k, note) = done.stopped.clone().unwrap();
        assert_eq!(k, 2);
        assert!(note.starts_with("item 2's branch is rebased here but could not be pushed: "), "{note}");
        assert_eq!((done.rebased, done.pushed), (vec![2], vec![]));
        // The next Restack is not fooled by item 1's own commits, which the
        // remote's item 2 still holds and the squash has no equivalent of:
        // it pushes item 2, then restacks item 3 on it.
        let again = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(again.stopped, None);
        assert_eq!((again.rebased, again.pushed, again.retargeted), (vec![3], vec![2, 3], vec![2]));
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "origin/main..feat/big-2"]), "1");
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
    }

    #[test]
    fn restack_repairs_an_item_whose_push_failed_two_above_a_squash_merge() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let forge = squash_item_1(repo);
        // Item 2 goes through; item 3 is rebased on it, and its push fails.
        let done = restack_kept(&git, &failing_push_of("feat/big-3"), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped.as_ref().map(|(k, _)| *k), Some(3));
        assert_eq!((done.rebased, done.pushed), (vec![2, 3], vec![2]));
        // The next Restack pushes item 3, with no remote-only note.
        let again = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(again.stopped, None);
        assert_eq!((again.rebased, again.pushed), (vec![], vec![3]));
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
    }

    /// Commit `file` with `body` to `branch` on the bare `origin` from a
    /// clone of its own (a commit made on GitHub); the new commit.
    fn commit_from_elsewhere(origin: &Path, branch: &str, file: &str, body: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let url = origin.to_string_lossy().to_string();
        git_in(dir.path(), &["clone", "-q", &url, "c"]);
        let clone = dir.path().join("c");
        git_in(&clone, &["config", "user.name", "o"]);
        git_in(&clone, &["config", "user.email", "o@o"]);
        git_in(&clone, &["config", "commit.gpgsign", "false"]);
        git_in(&clone, &["switch", "-q", branch]);
        commit_file(&clone, file, body, "on GitHub");
        git_in(&clone, &["push", "-q", "origin", branch]);
        git_in(&clone, &["rev-parse", "HEAD"])
    }

    /// Item 1 squash-merged, then a commit on GitHub to item 2 writes `x`
    /// as `body` (item 2's own commit wrote it `2`); Restack. Item 3 must
    /// end with only its own commit on item 2's new tip, with that `x`.
    fn restack_keeps_a_remote_change_below_above_a_squash(body: &str) {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let forge = squash_item_1(repo);
        commit_from_elsewhere(origin, "feat/big-2", "x", body);
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped, None, "{body}");
        assert_eq!((done.rebased.clone(), done.pushed.clone()), (vec![2, 3], vec![2, 3]), "{body}");
        assert!(is_ancestor(repo, "origin/main", "feat/big-2"), "{body}");
        assert_eq!(git_in(repo, &["show", "feat/big-2:x"]), body);
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"), "{body}");
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1", "{body}");
        // The change made on GitHub is kept in item 3, not undone by a
        // replay of item 2's old commit.
        assert_eq!(git_in(repo, &["show", "feat/big-3:x"]), body);
        assert_eq!(git_in(repo, &["show", "feat/big-3:three"]), "3");
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
    }

    /// As [`restack_keeps_a_remote_change_below_above_a_squash`], but an
    /// earlier Restack had already moved item 2 onto main (from item 1's
    /// merged head) and pushed it, and stopped before item 3: item 3 still
    /// holds item 2's old commit and item 1's own commits. Then the commit
    /// on GitHub to item 2.
    fn restack_keeps_a_remote_change_below_a_rewritten_item(body: &str) {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let one = branch_tip(repo, "feat/big-1");
        let forge = squash_item_1(repo);
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rebase", "-q", "--onto", "origin/main", &one]);
        git_in(repo, &["push", "-q", "--force", "origin", "feat/big-2"]);
        // That Restack kept item 2's new cut point; item 3's is unchanged.
        cuts.insert(2, git_in(repo, &["rev-parse", "origin/main"]));
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        commit_from_elsewhere(origin, "feat/big-2", "x", body);
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped, None, "{body}");
        assert_eq!((done.rebased.clone(), done.pushed.clone()), (vec![3], vec![3]), "{body}");
        assert_eq!(git_in(repo, &["show", "feat/big-2:x"]), body);
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"), "{body}");
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1", "{body}");
        assert_eq!(git_in(repo, &["show", "feat/big-3:x"]), body);
        assert_eq!(git_in(repo, &["show", "feat/big-3:three"]), "3");
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
    }

    #[test]
    fn restack_keeps_a_remote_change_below_an_item_an_earlier_restack_moved() {
        // A revert of item 2's line, and an overlapping rewrite of it.
        restack_keeps_a_remote_change_below_a_rewritten_item("1");
        restack_keeps_a_remote_change_below_a_rewritten_item("2b");
    }

    /// `f`'s seven lines, `line <n>` but for `changed`.
    fn seven_lines(changed: &[(usize, &str)]) -> String {
        (1..=7)
            .map(|n| changed.iter().find(|(l, _)| *l == n).map_or(format!("line {n}"), |(_, t)| t.to_string()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The stack with `f`: item 1 adds it, item 2 is cut from there and
    /// changes its line 4 (`four`), item 3 is cut from item 2 and adds
    /// `three`; all pushed. Then an earlier Restack's
    /// work: item 1 changes line 2 (inside item 2's hunk's context), item 2
    /// is rebased onto it and both pushed, and that Restack stopped before
    /// item 3, which still holds item 2's old commit. Then a commit on
    /// GitHub to item 2 sets line 4 back. The worktree is on item 3.
    fn stack_with_item_2_moved_and_reverted_on_github() -> (tempfile::TempDir, tempfile::TempDir, Cuts) {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "f", &seven_lines(&[]), "f");
        // Items 2 and 3 start again from there, each with one commit.
        cuts.insert(2, branch_tip(repo, "feat/big-1"));
        git_in(repo, &["switch", "-qC", "feat/big-2", "feat/big-1"]);
        commit_file(repo, "f", &seven_lines(&[(4, "four")]), "four");
        cuts.insert(3, branch_tip(repo, "feat/big-2"));
        git_in(repo, &["switch", "-qC", "feat/big-3", "feat/big-2"]);
        commit_file(repo, "three", "3", "item 3");
        for k in 1..=3 {
            git_in(repo, &["push", "-qf", "origin", &format!("feat/big-{k}")]);
        }
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "f", &seven_lines(&[(2, "two")]), "two");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rebase", "-q", "feat/big-1"]);
        // The earlier Restack kept item 2's new cut point.
        cuts.insert(2, branch_tip(repo, "feat/big-1"));
        for k in 1..=2 {
            git_in(repo, &["push", "-qf", "origin", &format!("feat/big-{k}")]);
        }
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        commit_from_elsewhere(origin, "feat/big-2", "f", &seven_lines(&[(2, "two")]));
        (dir, remote, cuts)
    }

    /// Restack moves item 3 from its cut point, item 2's old tip: only its
    /// own commit is replayed, so the change made on GitHub stays, however
    /// little item 2's reflog says.
    fn restack_keeps_the_github_change_from_the_cut_point(repo: &Path, origin: &Path, cuts: &mut Cuts) {
        let git = GitWorktrees::new(NoPromptRunner);
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, cuts, 3).unwrap();
        assert_eq!(done.stopped, None);
        assert_eq!((done.rebased.clone(), done.pushed.clone()), (vec![3], vec![3]));
        assert_eq!(git_in(repo, &["show", "feat/big-2:f"]), seven_lines(&[(2, "two")]));
        assert_eq!(git_in(repo, &["show", "feat/big-3:f"]), seven_lines(&[(2, "two")]));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        assert_eq!(cuts[&3], branch_tip(repo, "feat/big-2"), "item 3's new cut point");
        assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
    }

    #[test]
    fn restack_moves_from_the_cut_point_when_item_2s_reflog_lost_its_old_commits() {
        let (dir, remote, mut cuts) = stack_with_item_2_moved_and_reverted_on_github();
        let (repo, origin) = (dir.path(), remote.path());
        // Item 2's reflog lost every entry of its old commits (expired),
        // keeping only those its tip still holds (fp1).
        let tip = branch_tip(repo, "feat/big-2");
        let entries = git_in(repo, &["log", "-g", "--format=%H", "refs/heads/feat/big-2"]);
        let gone: Vec<usize> = entries
            .lines()
            .enumerate()
            .filter(|(_, h)| !is_ancestor(repo, h, &tip))
            .map(|(i, _)| i)
            .collect();
        assert!(!gone.is_empty());
        for at in gone.into_iter().rev() {
            git_in(repo, &["reflog", "delete", &format!("refs/heads/feat/big-2@{{{at}}}")]);
        }
        restack_keeps_the_github_change_from_the_cut_point(repo, origin, &mut cuts);
    }

    #[test]
    fn restack_moves_from_the_cut_point_when_item_2_has_no_reflog() {
        let (dir, remote, mut cuts) = stack_with_item_2_moved_and_reverted_on_github();
        let (repo, origin) = (dir.path(), remote.path());
        // Item 2 has no reflog (a new clone, say) (fp2).
        std::fs::remove_file(repo.join(".git/logs/refs/heads/feat/big-2")).unwrap();
        restack_keeps_the_github_change_from_the_cut_point(repo, origin, &mut cuts);
    }

    #[test]
    fn restack_stops_at_an_item_with_no_cut_point() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let git = GitWorktrees::new(NoPromptRunner);
        // Runs from before cut points were kept: none (item 1 needs none).
        let mut cuts: Cuts = BTreeMap::new();
        main_moves_on(repo, "c");
        let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
        let done = restack(&git, &net(), &RestackForge::default(), repo, "feat/big", &items_cut(3, &cuts)).unwrap();
        assert_eq!(done.stopped, Some((2, unclear_base_note(2))));
        assert_eq!((done.rebased.clone(), done.pushed.clone()), (vec![1], vec![1]));
        assert_eq!(
            restack_note("Big", &Ok(done)).0,
            format!("‘Big’: Restack rebased and pushed item 1, then stopped at item 2: {}", unclear_base_note(2))
        );
        assert_eq!((branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3")), (two.clone(), three.clone()));
        assert_eq!((branch_tip(origin, "feat/big-2"), branch_tip(origin, "feat/big-3")), (two, three));
        // A cut point that is not in the item's history is no better.
        cuts.insert(2, git_in(repo, &["rev-parse", "main"]));
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped, Some((2, unclear_base_note(2))));
        assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
    }

    #[test]
    fn restack_keeps_item_1s_spec_and_plan_and_feeds_its_cut_points_forward() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // main moves on twice, each time followed by a Restack.
        for file in ["c", "d"] {
            main_moves_on(repo, file);
            let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
            assert_eq!(done.stopped, None, "{file}");
            assert_eq!(done.rebased, [1, 2, 3], "{file}");
            // Item 1 keeps the idea's plan, committed on the task branch
            // before the split; each item has just its own commits.
            assert_eq!(git_in(repo, &["show", "feat/big-1:plan.md"]), "plan");
            assert!(is_ancestor(repo, "origin/main", "feat/big-1"));
            for k in 2..=3 {
                let range = format!("feat/big-{}..feat/big-{k}", k - 1);
                assert_eq!(git_in(repo, &["rev-list", "--count", &range]), "1", "{file} {k}");
                // Each one's cut point is now the tip it sits on.
                assert_eq!(cuts[&k], branch_tip(repo, &format!("feat/big-{}", k - 1)), "{file} {k}");
            }
            assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
        }
    }

    #[test]
    fn restack_notes_each_cut_point_for_its_run() {
        let done = Ok(Restacked {
            cut: vec![(2, "c2".into()), (3, "c3".into())],
            ..Default::default()
        });
        let ids = [(1, "r-1".to_string()), (2, "r-2".to_string()), (3, "r-3".to_string())];
        assert_eq!(
            restack_cut_updates(&ids, &done),
            [("r-2".to_string(), "c2".to_string()), ("r-3".to_string(), "c3".to_string())]
        );
        // Kept even when it stopped after them; nothing when it did not
        // start, or for an item it was not given.
        let stopped = Ok(Restacked {
            cut: vec![(2, "c2".into()), (9, "c9".into())],
            stopped: Some((3, "x".into())),
            ..Default::default()
        });
        assert_eq!(restack_cut_updates(&ids, &stopped), [("r-2".to_string(), "c2".to_string())]);
        assert!(restack_cut_updates(&ids, &Err("no".into())).is_empty());
    }

    /// Item 2 gains a commit adding `f` and `h`; item 3 is cut again from
    /// there; all pushed. Then item 2's run is reworked: that commit is
    /// amended to drop `h`, pushed, and the reflog entries no branch holds
    /// any more expire (as `git gc` expires them). The worktree is on item 3.
    fn stack_with_item_2_amended() -> (tempfile::TempDir, tempfile::TempDir, Cuts) {
        let (dir, remote) = stacked_repo();
        let repo = dir.path();
        let mut cuts = stack_cuts(repo);
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        std::fs::write(repo.join("f"), "f").unwrap();
        std::fs::write(repo.join("h"), "h").unwrap();
        git_in(repo, &["add", "f", "h"]);
        git_in(repo, &["commit", "-qm", "item 2, more"]);
        cuts.insert(3, branch_tip(repo, "feat/big-2"));
        git_in(repo, &["switch", "-qC", "feat/big-3", "feat/big-2"]);
        commit_file(repo, "three", "3", "item 3");
        for k in 1..=3 {
            git_in(repo, &["push", "-qf", "origin", &format!("feat/big-{k}")]);
        }
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rm", "-q", "h"]);
        git_in(repo, &["commit", "-q", "--amend", "-m", "item 2, more, h dropped"]);
        git_in(repo, &["push", "-qf", "origin", "feat/big-2"]);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        git_in(repo, &["reflog", "expire", "--expire-unreachable=now", "refs/heads/feat/big-2"]);
        (dir, remote, cuts)
    }

    /// After Restack, item 3 holds only its own commit on item 2, without
    /// the `h` item 2 dropped.
    fn item_3_has_only_its_own_commit(repo: &Path, origin: &Path, done: &Restacked) {
        assert_eq!(done.stopped, None);
        assert!(done.rebased.contains(&3) && done.pushed.contains(&3), "{done:?}");
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert!(git_in(repo, &["ls-tree", "--name-only", "feat/big-3"]).lines().all(|f| f != "h"), "h came back");
        assert_eq!(git_in(repo, &["show", "feat/big-3:f"]), "f");
        assert_eq!(git_in(repo, &["show", "feat/big-3:three"]), "3");
        assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
    }

    #[test]
    fn restack_never_brings_back_what_an_amend_dropped_below() {
        let (dir, remote, mut cuts) = stack_with_item_2_amended();
        let (repo, origin) = (dir.path(), remote.path());
        let git = GitWorktrees::new(NoPromptRunner);
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        item_3_has_only_its_own_commit(repo, origin, &done);
    }

    #[test]
    fn restack_never_brings_back_what_an_amend_dropped_above_a_squash() {
        let (dir, remote, mut cuts) = stack_with_item_2_amended();
        let (repo, origin) = (dir.path(), remote.path());
        let git = GitWorktrees::new(NoPromptRunner);
        let forge = squash_item_1(repo);
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert!(is_ancestor(repo, "origin/main", "feat/big-2"));
        item_3_has_only_its_own_commit(repo, origin, &done);
    }

    /// Item 2 gains a commit adding `f` and `h` (`X`), pushed; the worktree
    /// is left on item 2.
    fn item_2_gains_f_and_h(repo: &Path) {
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        std::fs::write(repo.join("f"), "f").unwrap();
        std::fs::write(repo.join("h"), "h").unwrap();
        git_in(repo, &["add", "f", "h"]);
        git_in(repo, &["commit", "-qm", "item 2, more"]);
        git_in(repo, &["push", "-q", "origin", "feat/big-2"]);
    }

    /// Item 2's last commit is amended to drop `h`, and force-pushed; the
    /// worktree is left on item 2.
    fn item_2_drops_h(repo: &Path) {
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rm", "-q", "h"]);
        git_in(repo, &["commit", "-q", "--amend", "-m", "item 2, more, h dropped"]);
        git_in(repo, &["push", "-qf", "origin", "feat/big-2"]);
    }

    /// GitHub's "Update branch" on `branch`'s PR: `from` merged into it on
    /// the bare `origin`.
    fn update_branch_on_github(origin: &Path, branch: &str, from: &str) {
        let dir = tempfile::tempdir().unwrap();
        let url = origin.to_string_lossy().to_string();
        git_in(dir.path(), &["clone", "-q", &url, "c"]);
        let clone = dir.path().join("c");
        git_in(&clone, &["config", "user.name", "o"]);
        git_in(&clone, &["config", "user.email", "o@o"]);
        git_in(&clone, &["config", "commit.gpgsign", "false"]);
        git_in(&clone, &["switch", "-q", branch]);
        git_in(&clone, &["merge", "-q", "--no-edit", &format!("origin/{from}")]);
        git_in(&clone, &["push", "-q", "origin", branch]);
    }

    /// R31, route 1: GitHub merged item 2's commit `X` into item 3 ("Update
    /// branch"), which the R23 fast-forward brings here, and then `X` was
    /// amended. Item 3 still has its old cut point, under `X`. Moving it
    /// from there would replay `X` and bring `h` back; past the merge,
    /// nothing tells its own commits apart, so Restack stops at it, whether
    /// or not item 2's reflog still holds `X`.
    #[test]
    fn restack_stops_at_an_item_github_merged_the_item_below_into() {
        for expired in [false, true] {
            let (dir, remote) = stacked_repo();
            let (repo, origin) = (dir.path(), remote.path());
            let mut cuts = stack_cuts(repo);
            let git = GitWorktrees::new(NoPromptRunner);
            item_2_gains_f_and_h(repo);
            update_branch_on_github(origin, "feat/big-3", "feat/big-2");
            item_2_drops_h(repo);
            if expired {
                git_in(repo, &["reflog", "expire", "--expire-unreachable=now", "refs/heads/feat/big-2"]);
            }
            git_in(repo, &["switch", "-q", "feat/big-1"]);
            let merged = branch_tip(origin, "feat/big-3");
            let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
            assert_eq!(done.stopped, Some((3, unclear_base_note(3))), "{expired}");
            assert!(!done.rebased.contains(&3) && !done.pushed.contains(&3), "{expired} {done:?}");
            // Item 3 is as GitHub left it, here (fast-forwarded) and there.
            assert_eq!(branch_tip(repo, "feat/big-3"), merged, "{expired}");
            assert_eq!(branch_tip(origin, "feat/big-3"), merged, "{expired}");
            assert_eq!(git.current_branch(repo).unwrap(), "feat/big-1");
            assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
        }
    }

    /// Item 2 gains `X` (`f` and `h`); item 3 is moved onto it by hand (or
    /// by a Restack whose cut point was never saved), so its cut point is
    /// still item 2's tip from before `X`; both pushed. Then `X` is amended
    /// to drop `h`, and pushed. Item 2's reflog keeps `X`. The worktree is
    /// on item 3.
    fn stack_with_item_3_moved_by_hand_and_item_2_amended() -> (tempfile::TempDir, tempfile::TempDir, Cuts) {
        let (dir, remote) = stacked_repo();
        let repo = dir.path();
        let cuts = stack_cuts(repo);
        item_2_gains_f_and_h(repo);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        git_in(repo, &["rebase", "-q", "feat/big-2"]);
        git_in(repo, &["push", "-qf", "origin", "feat/big-3"]);
        item_2_drops_h(repo);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        (dir, remote, cuts)
    }

    /// R31, route 2: an item moved by hand onto a commit of the item below
    /// that was rewritten since is moved from where it left that item (the
    /// fork point, by the item below's reflog), newer than its stale cut
    /// point: `X` is not replayed, and `h` stays dropped.
    #[test]
    fn restack_moves_an_item_moved_by_hand_from_where_it_left_the_item_below() {
        let (dir, remote, mut cuts) = stack_with_item_3_moved_by_hand_and_item_2_amended();
        let (repo, origin) = (dir.path(), remote.path());
        let git = GitWorktrees::new(NoPromptRunner);
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        item_3_has_only_its_own_commit(repo, origin, &done);
        assert_eq!(cuts[&3], branch_tip(repo, "feat/big-2"), "item 3's new cut point");
    }

    /// ffreset.sh: item 3 has commits of its own (`three`, `four`), all
    /// pushed. By mistake, item 2 is fast-forwarded to item 3's tip and reset
    /// back; with `partial`, item 3 then gains another commit (`five`), so
    /// item 2's reflog holds an older tip of item 3. Item 2 then gains a
    /// commit; both pushed. The worktree is on item 3.
    fn stack_with_item_2_once_at_item_3(partial: bool) -> (tempfile::TempDir, tempfile::TempDir, Cuts) {
        let (dir, remote) = stacked_repo();
        let repo = dir.path();
        let cuts = stack_cuts(repo);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        commit_file(repo, "four", "4", "item 3, more");
        git_in(repo, &["push", "-q", "origin", "feat/big-3"]);
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["merge", "-q", "--ff-only", "feat/big-3"]);
        git_in(repo, &["reset", "-q", "--hard", &cuts[&3]]);
        if partial {
            git_in(repo, &["switch", "-q", "feat/big-3"]);
            commit_file(repo, "five", "5", "item 3, later");
            git_in(repo, &["push", "-q", "origin", "feat/big-3"]);
            git_in(repo, &["switch", "-q", "feat/big-2"]);
        }
        commit_file(repo, "g", "2", "item 2, more");
        git_in(repo, &["push", "-qf", "origin", "feat/big-2"]);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        (dir, remote, cuts)
    }

    /// R33: a fork point at item 3's own commits (item 2's reflog holds
    /// them from the mistake) is refused, so Restack stops at item 3 rather
    /// than moving it without them, and pushing that.
    #[test]
    fn restack_stops_when_the_item_below_once_held_the_items_own_commits() {
        for partial in [false, true] {
            let (dir, remote, mut cuts) = stack_with_item_2_once_at_item_3(partial);
            let (repo, origin) = (dir.path(), remote.path());
            let git = GitWorktrees::new(NoPromptRunner);
            let three = branch_tip(repo, "feat/big-3");
            assert_eq!(branch_tip(origin, "feat/big-3"), three, "{partial}");
            let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
            assert_eq!(done.stopped, Some((3, unclear_base_note(3))), "{partial}");
            assert!(!done.rebased.contains(&3) && !done.pushed.contains(&3), "{partial} {done:?}");
            assert_eq!(branch_tip(repo, "feat/big-3"), three, "{partial}");
            assert_eq!(branch_tip(origin, "feat/big-3"), three, "{partial}");
            assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
        }
    }

    /// R33: sync_base with such a fork point falls back to its plain
    /// rebase, which keeps the item's own commits.
    #[test]
    fn sync_base_keeps_the_items_own_commits_the_item_below_once_held() {
        let (dir, _remote, cuts) = stack_with_item_2_once_at_item_3(true);
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        let (synced, _) =
            sync_base(&git, &net(), repo, "origin", "feat/big-2", None, Some((&cuts[&3], "feat/big-2")), false).unwrap();
        assert_eq!(synced, Synced::Rebased);
        assert!(is_ancestor(repo, "feat/big-2", "feat/big-3"));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "3");
        for (file, body) in [("three", "3"), ("four", "4"), ("five", "5")] {
            assert_eq!(git_in(repo, &["show", &format!("feat/big-3:{file}")]), body);
        }
    }

    /// An item's cut point never moves back to a commit under it (R31): an
    /// item already on its base keeps a newer cut point, so a commit the
    /// item below dropped since is not taken for the item's own.
    #[test]
    fn restack_keeps_a_newer_cut_point_of_an_item_already_on_its_base() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        // Item 1 gains `d`; item 2 is moved onto it as sync_base moves it,
        // so its cut point is item 1's new tip; both pushed.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "d", "d", "item 1, d");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rebase", "-q", "feat/big-1"]);
        cuts.insert(2, branch_tip(repo, "feat/big-1"));
        for k in 1..=2 {
            git_in(repo, &["push", "-qf", "origin", &format!("feat/big-{k}")]);
        }
        // Item 1 then drops `d` again, here and on the remote.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        git_in(repo, &["reset", "-q", "--hard", "HEAD~1"]);
        git_in(repo, &["push", "-qf", "origin", "feat/big-1"]);
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        let newer = cuts[&2].clone();
        // Item 2 sits on item 1 already: its cut point stays where it was.
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 2).unwrap();
        assert_eq!(done.stopped, None);
        assert!(done.rebased.is_empty());
        assert_eq!(cuts[&2], newer);
        // Once item 1 moves, item 2 is moved without `d`.
        main_moves_on(repo, "c");
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 2).unwrap();
        assert_eq!(done.stopped, None);
        assert_eq!(done.rebased, [1, 2]);
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-1..feat/big-2"]), "1");
        assert!(git_in(repo, &["ls-tree", "--name-only", "feat/big-2"]).lines().all(|f| f != "d"), "d came back");
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
    }

    #[test]
    fn a_cut_point_moves_only_forward() {
        let dir = temp_repo();
        let repo = dir.path();
        let git = GitWorktrees::new(NoPromptRunner);
        let base = branch_tip(repo, "main");
        commit_file(repo, "b", "1", "b");
        let b = branch_tip(repo, "main");
        commit_file(repo, "c", "1", "c");
        let c = branch_tip(repo, "main");
        // None yet, or a newer one: it moves.
        assert!(cut_moves(&git, repo, None, &b));
        assert!(cut_moves(&git, repo, Some(&base), &b));
        assert!(cut_moves(&git, repo, Some(&b), &b));
        // Back to an older one: it stays.
        assert!(!cut_moves(&git, repo, Some(&c), &b));
        // An old one that marks nothing here (not a commit here, or not in
        // the branch's history) is no cut point: it moves.
        assert!(cut_moves(&git, repo, Some("0123456789abcdef0123456789abcdef01234567"), &b));
        git_in(repo, &["switch", "-qc", "other", &base]);
        commit_file(repo, "o", "1", "o");
        let o = branch_tip(repo, "other");
        git_in(repo, &["switch", "-q", "main"]);
        assert!(cut_moves(&git, repo, Some(&o), &b));
    }

    /// The item above a merged item, moved onto commits its branch gained
    /// after the merge (`T`): Restack would drop them as the merged item's
    /// work, so it stops (R31). Moved by the app (its cut point is `T`) or
    /// by hand (its cut point is the merged head, and item 1's reflog says
    /// it left item 1 at `T`).
    #[test]
    fn restack_stops_above_a_merged_item_that_gained_a_commit_after_its_merge() {
        for by_app in [true, false] {
            let (dir, remote) = stacked_repo();
            let (repo, origin) = (dir.path(), remote.path());
            let mut cuts = stack_cuts(repo);
            let git = GitWorktrees::new(NoPromptRunner);
            // Item 1's PR merged at H; its branch here then gained a commit
            // (T), which item 2 was put on (and item 3 on item 2).
            let forge = squash_item_1(repo);
            git_in(repo, &["switch", "-q", "feat/big-1"]);
            commit_file(repo, "late", "1", "after the merge");
            for k in 2..=3 {
                git_in(repo, &["switch", "-q", &format!("feat/big-{k}")]);
                git_in(repo, &["rebase", "-q", &format!("feat/big-{}", k - 1)]);
            }
            if by_app {
                cuts.insert(2, branch_tip(repo, "feat/big-1"));
            }
            cuts.insert(3, branch_tip(repo, "feat/big-2"));
            let (two, three) = (branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3"));
            let pushed = branch_tip(origin, "feat/big-2");
            let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
            assert_eq!(done.stopped, Some((2, unclear_base_note(2))), "{by_app}");
            assert!(done.rebased.is_empty() && done.pushed.is_empty(), "{by_app} {done:?}");
            // T stays in item 2, which is untouched here and there.
            assert_eq!(git_in(repo, &["show", "feat/big-2:late"]), "1", "{by_app}");
            assert_eq!((branch_tip(repo, "feat/big-2"), branch_tip(repo, "feat/big-3")), (two, three));
            assert_eq!(branch_tip(origin, "feat/big-2"), pushed, "{by_app}");
            assert!(git.is_clean(repo).unwrap() && no_rebase_left(repo));
        }
    }

    /// After a merge commit (not a squash), the merged head is in the
    /// default branch, under the cut point Restack gave the item above: it
    /// is moved again each time main moves, with no stop.
    #[test]
    fn restack_moves_the_item_above_an_item_merged_with_a_merge_commit_each_time() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let one = branch_tip(repo, "feat/big-1");
        git_in(repo, &["switch", "-q", "main"]);
        git_in(repo, &["merge", "-q", "--no-ff", "-m", "Merge #1", "feat/big-1"]);
        git_in(repo, &["push", "-q", "origin", "main"]);
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let forge = RestackForge {
            merged: vec![(format!("{PR}1"), one)],
            ..Default::default()
        };
        for file in ["c", "d"] {
            let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
            assert_eq!(done.stopped, None, "{file}");
            assert_eq!(done.rebased, [2, 3], "{file}");
            assert_eq!(git_in(repo, &["rev-list", "--count", "origin/main..feat/big-2"]), "1", "{file}");
            assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1", "{file}");
            assert_eq!(branch_tip(origin, "feat/big-3"), branch_tip(repo, "feat/big-3"));
            main_moves_on(repo, file);
        }
    }

    /// Restack moves an item onto the branch below, by its full name: a tag
    /// named like it is not its base (R31).
    #[test]
    fn restack_moves_onto_the_branch_below_not_a_tag_named_like_it() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let base = branch_tip(repo, "main");
        git_in(repo, &["tag", "feat/big-1", &base]);
        main_moves_on(repo, "c");
        let done = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped, None);
        assert_eq!(done.rebased, [1, 2, 3]);
        let one = branch_tip(repo, "feat/big-1");
        assert!(is_ancestor(repo, &one, "refs/heads/feat/big-2"));
        assert_eq!(cuts[&2], one, "item 2's cut point is the commit it was moved onto");
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
    }

    /// The item above a merged item whose PR head was not read and whose
    /// branch is gone here is still not the lowest item: it is moved from
    /// its cut point, not plainly rebased, which would replay the merged
    /// item's commits onto their squash (R31).
    #[test]
    fn restack_moves_the_item_above_a_merged_item_it_knows_nothing_of_from_its_cut_point() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        squash_item_1(repo);
        git_in(repo, &["branch", "-qD", "feat/big-1"]);
        let forge = RestackForge {
            merged: vec![(format!("{PR}1"), String::new())],
            ..Default::default()
        };
        let done = restack_kept(&git, &net(), &forge, repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped, None);
        assert_eq!(done.rebased, [2, 3]);
        assert_eq!(git_in(repo, &["rev-list", "--count", "origin/main..feat/big-2"]), "1");
        assert_eq!(git_in(repo, &["show", "feat/big-2:x"]), "2");
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
    }

    #[test]
    fn sync_base_replays_from_a_cut_point_above_item_1_only() {
        // Item 1 keeps the spec and plan below it (R30); a run that is not
        // an item has no cut point.
        assert_eq!(sync_cut(None, Some("c"), "origin/main"), None);
        assert_eq!(sync_cut(Some(1), Some("c"), "origin/main"), None);
        assert_eq!(sync_cut(Some(2), Some("c"), "feat/big-1"), Some(("c", "feat/big-1")));
        assert_eq!(sync_cut(Some(2), None, "feat/big-1"), None);
    }

    /// sync_base moves an item above item 1 from its cut point, or from
    /// where it left the item below when that is newer (R31), as Restack
    /// does; the commit it now sits on is its new cut point, even when the
    /// item below was rewritten under the old one.
    #[test]
    fn sync_base_replays_only_an_items_own_commits() {
        let git = GitWorktrees::new(NoPromptRunner);
        // Item 2 amended, its reflog expired: from the cut point.
        let (dir, _remote, cuts) = stack_with_item_2_amended();
        let repo = dir.path();
        let (synced, at) =
            sync_base(&git, &net(), repo, "origin", "feat/big-2", None, Some((&cuts[&3], "feat/big-2")), false).unwrap();
        assert_eq!(synced, Synced::Rebased);
        let two = branch_tip(repo, "feat/big-2");
        assert_eq!(at.as_deref(), Some(two.as_str()));
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert!(git_in(repo, &["ls-tree", "--name-only", "feat/big-3"]).lines().all(|f| f != "h"), "h came back");
        assert_eq!(synced_cut(&git, repo, Some(&cuts[&3]), &synced, at), Some(two));
        // Item 3 moved by hand, its cut point stale: from the fork point.
        let (dir, _remote, cuts) = stack_with_item_3_moved_by_hand_and_item_2_amended();
        let repo = dir.path();
        let (synced, _) =
            sync_base(&git, &net(), repo, "origin", "feat/big-2", None, Some((&cuts[&3], "feat/big-2")), false).unwrap();
        assert_eq!(synced, Synced::Rebased);
        assert_eq!(git_in(repo, &["rev-list", "--count", "feat/big-2..feat/big-3"]), "1");
        assert!(git_in(repo, &["ls-tree", "--name-only", "feat/big-3"]).lines().all(|f| f != "h"), "h came back");
        // Up to date: the commit it sits on, unless that is older than its
        // cut point.
        let three = branch_tip(repo, "feat/big-3");
        let (synced, at) = sync_base(&git, &net(), repo, "origin", "feat/big-2", None, None, false).unwrap();
        assert_eq!(synced, Synced::UpToDate);
        let two = branch_tip(repo, "feat/big-2");
        assert_eq!(synced_cut(&git, repo, Some(&two), &synced, at.clone()), Some(two.clone()));
        assert_eq!(synced_cut(&git, repo, Some(&three), &synced, at), None);
        assert_eq!(synced_cut(&git, repo, None, &Synced::Published("origin".into()), None), None);
    }

    #[test]
    fn restack_keeps_a_revert_made_on_github_below_above_a_squash() {
        // Item 2 wrote `x` 1 → 2; the GitHub commit sets it back to 1.
        restack_keeps_a_remote_change_below_above_a_squash("1");
    }

    #[test]
    fn restack_keeps_an_overlapping_change_made_on_github_below_above_a_squash() {
        // The GitHub commit rewrites the line item 2's commit wrote: a
        // replay of that commit would conflict.
        restack_keeps_a_remote_change_below_above_a_squash("2b");
    }

    #[test]
    fn restack_repairs_a_push_that_failed_after_a_rebase_moved_its_context() {
        let (dir, remote) = stacked_repo();
        let (repo, origin) = (dir.path(), remote.path());
        let mut cuts = stack_cuts(repo);
        let git = GitWorktrees::new(NoPromptRunner);
        let lines = |changed: &[(usize, &str)]| {
            (1..=7)
                .map(|n| changed.iter().find(|(l, _)| *l == n).map_or(format!("line {n}"), |(_, t)| t.to_string()))
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Item 1 adds `f`; item 2 changes its line 4; both pushed.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "f", &lines(&[]), "f");
        git_in(repo, &["switch", "-q", "feat/big-2"]);
        git_in(repo, &["rebase", "-q", "feat/big-1"]);
        commit_file(repo, "f", &lines(&[(4, "four")]), "four");
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        git_in(repo, &["rebase", "-q", "feat/big-2"]);
        // Each moved onto the one below as the app's sync_base moves them.
        cuts.insert(2, branch_tip(repo, "feat/big-1"));
        cuts.insert(3, branch_tip(repo, "feat/big-2"));
        for k in 1..=3 {
            git_in(repo, &["push", "-qf", "origin", &format!("feat/big-{k}")]);
        }
        // Item 1 then changes line 2, inside item 2's hunk's context: item 2
        // rebases cleanly, but its patch is no longer the same one.
        git_in(repo, &["switch", "-q", "feat/big-1"]);
        commit_file(repo, "f", &lines(&[(2, "two")]), "two");
        git_in(repo, &["switch", "-q", "feat/big-3"]);
        let failing = failing_push_of("feat/big-2");
        let done = restack_kept(&git, &failing, &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        assert_eq!(done.stopped.as_ref().map(|(k, _)| *k), Some(2));
        assert_eq!((done.rebased, done.pushed), (vec![2], vec![1]));
        // Item 2's branch here held the remote's work (its reflog shows it):
        // the next Restack pushes it, with no remote-only note.
        let again = restack_kept(&git, &net(), &RestackForge::default(), repo, &mut cuts, 3).unwrap();
        assert_eq!(again.stopped, None);
        assert_eq!(again.pushed, [2, 3]);
        assert_eq!(branch_tip(origin, "feat/big-2"), branch_tip(repo, "feat/big-2"));
        assert_eq!(git_in(repo, &["show", "feat/big-2:f"]), lines(&[(2, "two"), (4, "four")]));
    }

    #[test]
    fn restack_notes_say_what_moved_and_where_it_stopped() {
        let note = |done: Result<Restacked, String>| restack_note("Big", &done);
        assert_eq!(
            note(Ok(Restacked::default())),
            ("Restack: the stack is already up to date".to_string(), false)
        );
        let moved = Restacked {
            rebased: vec![2, 3],
            pushed: vec![2, 3],
            retargeted: vec![2],
            based: vec![(format!("{PR}5"), "main".into())],
            ..Default::default()
        };
        assert_eq!(
            note(Ok(moved.clone())),
            ("Restack: rebased and pushed items 2 and 3; based PR #5 on main".to_string(), false)
        );
        let mixed = Restacked {
            rebased: vec![1, 2, 3, 5],
            pushed: vec![1, 2, 3, 4],
            retargeted: vec![2, 4],
            based: vec![(format!("{PR}5"), "main".into()), (format!("{PR}7"), "main".into())],
            ..Default::default()
        };
        assert_eq!(
            note(Ok(mixed)).0,
            "Restack: rebased and pushed items 1, 2 and 3; rebased item 5; pushed item 4; based PRs #5 and #7 on main"
        );
        // A PR whose URL has no number is named by its item.
        let unnumbered = Restacked {
            retargeted: vec![2],
            based: vec![("https://example.com/x".into(), "main".into())],
            ..Default::default()
        };
        assert_eq!(note(Ok(unnumbered)).0, "Restack: based the PR of item 2 on main");
        let stopped = Restacked {
            rebased: vec![1],
            stopped: Some((2, "the branch conflicts with feat/big-1: x; resolve it and Retry".into())),
            ..Default::default()
        };
        assert_eq!(
            note(Ok(stopped)),
            (
                "‘Big’: Restack rebased item 1, then stopped at item 2: the branch conflicts with feat/big-1: x; resolve it and Retry"
                    .to_string(),
                true
            )
        );
        assert_eq!(
            note(Err(DIRTY_TREE_NOTE.into())),
            (format!("‘Big’: Restack did not start: {DIRTY_TREE_NOTE}"), true)
        );
        let lost = Restacked {
            not_back: Some("could not switch back".into()),
            ..moved
        };
        assert!(note(Ok(lost)).1);
        // A push that failed for another reason than the lease says so.
        assert_eq!(
            push_refused_note(1, "fatal: could not read Username"),
            "item 1's branch is rebased here but could not be pushed: fatal: could not read Username"
        );
    }

    /// Save each of `runs` as a run of task `slug` under `tasks_root`.
    fn save_runs(tasks_root: &Path, slug: &str, runs: &[Run]) {
        for run in runs {
            let mut run = run.clone();
            run.task_id = slug.into();
            ::factory::save_run(&::factory::runs_dir(tasks_root, slug), &run).unwrap();
        }
    }

    /// An idea of Request to PR split into `n` items, all in their first
    /// state (item 1 queued, the rest held).
    fn split_chain(n: usize) -> (Run, Vec<Run>) {
        let bp = Blueprint::builtin();
        // Split as approving does, even a plan of one item (approving
        // that builds it as one run).
        let mut idea = planned_idea(&bp, n);
        let items = split_idea(&mut idea, &bp, "2", "feat/big", "origin/main").unwrap();
        (idea, items)
    }

    /// What the holder of a run does on disk while another instance shows
    /// it: its run moves on to `stage`.
    fn holder_moves_on(run: &mut Run, stage: &str) {
        let mut next = run.current().unwrap().clone();
        next.stage = stage.into();
        next.tab_id = Some(9);
        run.attempts.push(next);
        run.state = RunState::Running { stage: stage.into() };
    }

    /// Read the runs `state` does not hold from disk and land the read.
    fn refresh(state: &mut FactoryState, tasks_root: &Path) -> UnheldApplied {
        let read = unheld_request(&state.runs, tasks_root, true).map(read_unheld).unwrap_or_default();
        apply_unheld_read(&mut state.runs, tasks_root, read)
    }

    /// The modified time of every `run.json` under `dir`: what saving one
    /// would change.
    fn run_files(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path().join("run.json"))
            .filter_map(|p| Some((p.clone(), std::fs::metadata(&p).ok()?.modified().ok()?)))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_run_another_instance_drives_follows_its_saves() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let runs_dir = ::factory::runs_dir(&tasks_root, "t1");
        let bp = Blueprint::builtin();
        let mut run = m1_run();
        run.current_mut().unwrap().tab_id = Some(3);
        ::factory::save_run(&runs_dir, &run).unwrap();
        ::factory::save_blueprint_snapshot(&runs_dir, &run.id, &bp).unwrap();
        // The other instance holds it.
        let _theirs = ::factory::lease_run(&runs_dir, &run.id).unwrap().unwrap();
        let (mut state, _) = FactoryState::load(data.path(), &[task("t1", 1, false)]);
        assert!(!state.runs["run-1"].held());
        let progress = |state: &FactoryState| {
            let live = &state.runs["run-1"];
            factory_board::chip_progress(&factory_board::chip_marks(&live.blueprint, &live.run)).unwrap()
        };
        let before = progress(&state);
        // Nothing changed on disk: nothing to land.
        assert_eq!(refresh(&mut state, &tasks_root), UnheldApplied::default());
        // The holder moves the run on to the next stage and saves it.
        let next = factory_board::chip_marks(&bp, &run)[1].0.clone();
        holder_moves_on(&mut run, &next);
        ::factory::save_run(&runs_dir, &run).unwrap();
        let saved = run_files(&runs_dir);
        let applied = refresh(&mut state, &tasks_root);
        assert!(applied.changed);
        assert!(applied.free.is_empty());
        // Its worktree's agent status is counted again.
        assert_eq!(applied.cwds, vec![state.runs["run-1"].cwd.clone()]);
        let live = &state.runs["run-1"];
        assert_eq!(live.run, run);
        assert!(!live.held());
        assert!(shows_running(&live.run));
        let after = progress(&state);
        assert_eq!(after.at, before.at + 1);
        assert_eq!(after.current.as_ref().map(|(s, _)| s.as_str()), Some(next.as_str()));
        assert_eq!(
            factory_bar_text(Some(&live.blueprint), &live.run, live.held()).map(|(t, _)| t),
            Some(format!("Factory: {next} running (another openOrchestra instance is running it)"))
        );
        // Only read: no run was saved here.
        assert_eq!(run_files(&runs_dir), saved);
    }

    #[test]
    fn a_new_item_of_a_chain_another_instance_drives_is_shown() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let runs_dir = ::factory::runs_dir(&tasks_root, "t1");
        let (mut idea, mut items) = split_chain(2);
        idea.task_id = "t1".into();
        for item in &mut items {
            item.task_id = "t1".into();
        }
        ::factory::save_run(&runs_dir, &idea).unwrap();
        ::factory::save_run(&runs_dir, &items[0]).unwrap();
        let _leases: Vec<_> = [&idea, &items[0]]
            .iter()
            .map(|r| ::factory::lease_run(&runs_dir, &r.id).unwrap().unwrap())
            .collect();
        let (mut state, _) = FactoryState::load(data.path(), &[task("t1", 1, false)]);
        assert_eq!(state.runs.len(), 2);
        // The holder saves item 2; this instance had never seen it.
        ::factory::save_run(&runs_dir, &items[1]).unwrap();
        let _lease = ::factory::lease_run(&runs_dir, &items[1].id).unwrap().unwrap();
        assert!(refresh(&mut state, &tasks_root).changed);
        let added = &state.runs[&items[1].id];
        assert!(!added.held());
        assert_eq!(added.task_slug, "t1");
        assert_eq!(added.member_key, state.runs[&idea.id].member_key);
        // Once the holder starts item 2, the row is on it.
        let mut second = items[1].clone();
        let mut first = items[0].clone();
        first.state = RunState::Completed;
        second.state = RunState::Running { stage: "implement".into() };
        ::factory::save_run(&runs_dir, &first).unwrap();
        ::factory::save_run(&runs_dir, &second).unwrap();
        refresh(&mut state, &tasks_root);
        assert_eq!(
            newest_run_id(state.runs.values().map(|l| &l.run), "t1"),
            Some(items[1].id.clone())
        );
    }

    #[test]
    fn a_run_whose_file_is_gone_is_dropped() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let runs_dir = ::factory::runs_dir(&tasks_root, "t1");
        let run = m1_run();
        ::factory::save_run(&runs_dir, &run).unwrap();
        let _theirs = ::factory::lease_run(&runs_dir, &run.id).unwrap().unwrap();
        let (mut state, _) = FactoryState::load(data.path(), &[task("t1", 1, false)]);
        assert!(state.runs.contains_key("run-1"));
        std::fs::remove_file(runs_dir.join("run-1").join("run.json")).unwrap();
        assert!(refresh(&mut state, &tasks_root).changed);
        assert!(state.runs.is_empty());
    }

    #[test]
    fn a_run_whose_holder_quit_is_taken_over_and_its_result_read() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let runs_dir = ::factory::runs_dir(&tasks_root, "t1");
        let wt = tempfile::tempdir().unwrap();
        let bp = Blueprint::builtin();
        let mut run = m1_run();
        run.current_mut().unwrap().tab_id = Some(3);
        ::factory::save_run(&runs_dir, &run).unwrap();
        ::factory::save_blueprint_snapshot(&runs_dir, &run.id, &bp).unwrap();
        let mut t = task("t1", 1, false);
        t.members[0].path = wt.path().to_path_buf();
        let theirs = ::factory::lease_run(&runs_dir, &run.id).unwrap().unwrap();
        let (mut state, _) = FactoryState::load(data.path(), std::slice::from_ref(&t));
        // Held elsewhere: not free, and not taken.
        assert!(refresh(&mut state, &tasks_root).free.is_empty());
        let saved = run_files(&runs_dir);
        assert_eq!(
            take_over_chain(&mut state.runs, &state.workflows, &runs_dir, "t1", wt.path(), "", "run-1", "5"),
            None
        );
        assert!(!state.runs["run-1"].held());
        assert_eq!(run_files(&runs_dir), saved);
        // The stage's agent wrote its result, then the holder quit.
        let (_, result) = attempt_paths(&state.runs["run-1"]).unwrap();
        std::fs::create_dir_all(result.parent().unwrap()).unwrap();
        std::fs::write(&result, r#"{"status": "done", "outputs": {}}"#).unwrap();
        drop(theirs);
        // A process another test forks meanwhile shares the lock until it
        // execs: the next read finds it free, as the app's would 5 s on.
        let applied = (0..100)
            .find_map(|_| {
                let applied = refresh(&mut state, &tasks_root);
                if applied.free.is_empty() {
                    std::thread::sleep(Duration::from_millis(20));
                    return None;
                }
                Some(applied)
            })
            .unwrap();
        assert_eq!(applied.free, vec!["run-1".to_string()]);
        assert!(applied.seen["run-1"].result_written);
        // Its tab is not open here, but its result is written: taken over.
        assert_eq!(takeover_ready(&state.runs, &applied, |_, _| false), vec!["run-1".to_string()]);
        let parked = take_over_chain(&mut state.runs, &state.workflows, &runs_dir, "t1", wt.path(), "", "run-1", "5");
        assert_eq!(parked, Some(Vec::new()));
        let live = state.runs.get_mut("run-1").unwrap();
        assert!(live.held());
        // As after a restart: the tick takes it, and its written result is
        // read (on the second poll, once it is seen still) and applied.
        assert!(live.reloaded && ticks(live));
        assert_eq!(live.probe.poll(&result), None);
        assert!(matches!(live.probe.poll(&result), Some(Ok(_))));
        // Another instance can no longer take it.
        assert!(::factory::lease_run(&runs_dir, "run-1").unwrap().is_none());
    }

    #[test]
    fn a_stage_still_working_in_another_instances_tab_is_not_taken_over() {
        let mut run = m1_run();
        run.current_mut().unwrap().tab_id = Some(3);
        let seen = |result_written, session| StageSeen {
            tab_id: 3,
            attempts: 1,
            result_written,
            session,
        };
        // Its agent alive, or tmux could not tell, in a tab not open here.
        assert!(!may_take_over(&run, Some(&seen(false, Some(true))), false));
        assert!(!may_take_over(&run, Some(&seen(false, None)), false));
        // Not seen, or seen on another tab or attempt: not yet.
        assert!(!may_take_over(&run, None, false));
        let other_tab = StageSeen { tab_id: 4, ..seen(true, None) };
        assert!(!may_take_over(&run, Some(&other_tab), false));
        let older = StageSeen { attempts: 0, ..seen(true, None) };
        assert!(!may_take_over(&run, Some(&older), false));
        // Its result written, its tab open here or its session gone.
        assert!(may_take_over(&run, Some(&seen(true, None)), false));
        assert!(may_take_over(&run, Some(&seen(false, Some(true))), true));
        assert!(may_take_over(&run, Some(&seen(false, Some(false))), false));
        // No tab to wait on: a foreman stage, a CI watch, any other state.
        let mut foreman = m1_run();
        foreman.state = RunState::Running { stage: "create_pr".into() };
        assert!(may_take_over(&foreman, None, false));
        for state in [
            RunState::AwaitingApproval { stage: "triage".into() },
            RunState::Failed { stage: "triage".into(), reason: "no".into() },
            RunState::Completed,
        ] {
            run.state = state;
            assert!(may_take_over(&run, None, false));
        }
    }

    #[test]
    fn without_tmux_a_stage_agent_ends_with_the_app_that_ran_it() {
        let wt = tempfile::tempdir().unwrap();
        let mut run = m1_run();
        run.current_mut().unwrap().tab_id = Some(3);
        let seen = see_stage(&run, wt.path(), "k", false).unwrap();
        assert_eq!((seen.result_written, seen.session), (false, Some(false)));
        assert!(may_take_over(&run, Some(&seen), false));
        // No tab running a stage: nothing to see.
        run.state = RunState::Completed;
        assert_eq!(see_stage(&run, wt.path(), "k", false), None);
    }

    #[test]
    fn a_chain_is_taken_over_once_and_not_while_an_item_works_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let (idea, items) = split_chain(2);
        let unheld = |run: Run| {
            let mut live = leased(dir.path(), "t1", RunState::Completed);
            live.lease = None;
            live.run = run;
            live
        };
        // Item 1 under way, as a run with an attempt.
        let mut working = m1_run();
        working.id = items[0].id.clone();
        working.parent = items[0].parent.clone();
        working.item = items[0].item;
        working.state = RunState::Running { stage: "implement".into() };
        working.current_mut().unwrap().tab_id = Some(7);
        let runs: HashMap<String, LiveRun> = [idea.clone(), working.clone(), items[1].clone()]
            .into_iter()
            .map(|r| (r.id.clone(), unheld(r)))
            .collect();
        let mut applied = UnheldApplied {
            free: vec![idea.id.clone(), working.id.clone(), items[1].id.clone()],
            ..Default::default()
        };
        let alive = StageSeen {
            tab_id: 7,
            attempts: working.attempts.len(),
            result_written: false,
            session: Some(true),
        };
        applied.seen.insert(working.id.clone(), alive.clone());
        // Item 1's agent still works: the idea is not taken over either.
        assert!(takeover_ready(&runs, &applied, |_, _| false).is_empty());
        // Its tab open here: one takeover for the whole chain.
        assert_eq!(takeover_ready(&runs, &applied, |_, tab| tab == 7).len(), 1);
        // Its result written: the same.
        applied.seen.insert(working.id.clone(), StageSeen { result_written: true, ..alive });
        assert_eq!(takeover_ready(&runs, &applied, |_, _| false).len(), 1);
    }

    #[test]
    fn a_run_of_an_archived_task_is_never_taken_over() {
        assert!(takes_over(Some(&task("t1", 1, false))));
        assert!(!takes_over(Some(&task("t1", 1, true))));
        assert!(!takes_over(Some(&task("t1", 2, false))));
        assert!(!takes_over(None));
    }

    #[test]
    fn unheld_runs_are_read_one_read_at_a_time_and_only_when_there_are_any() {
        let t0 = Instant::now();
        assert!(unheld_refresh_due(false, None, t0));
        assert!(!unheld_refresh_due(true, None, t0));
        assert!(!unheld_refresh_due(false, Some(t0), t0 + Duration::from_secs(4)));
        assert!(unheld_refresh_due(false, Some(t0), t0 + UNHELD_REFRESH));
        assert!(!unheld_refresh_due(true, Some(t0), t0 + UNHELD_REFRESH));
        // Every run held here: no read at all.
        let dir = tempfile::tempdir().unwrap();
        let mine = leased(dir.path(), "t1", RunState::Running { stage: "triage".into() });
        let mut runs = HashMap::from([(mine.run.id.clone(), mine)]);
        assert!(unheld_request(&runs, dir.path(), true).is_none());
        runs.get_mut("run-1").unwrap().lease = None;
        let req = unheld_request(&runs, dir.path(), true).unwrap();
        assert_eq!(req.dirs.values().flatten().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["run-1"]);
    }

    #[test]
    fn items_of_an_unfinished_split_are_not_loaded() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        // The items were written, but the idea's Split never was: it still
        // waits on its plan's approval, and item 1 is queued on disk.
        let (_, items) = split_chain(2);
        let waiting = planned_idea(&Blueprint::builtin(), 2);
        save_runs(&tasks_root, "orphan", std::slice::from_ref(&waiting));
        save_runs(&tasks_root, "orphan", &items);
        // A stopped idea keeps its items.
        let (mut idea, mut kept) = split_chain(2);
        idea.id = "stopped".into();
        for item in &mut kept {
            item.parent = Some("stopped".into());
            item.id = item.id.replace("idea", "stopped");
        }
        let bp = Blueprint::builtin();
        assert!(idea.stop_idea(&mut kept, &bp, "3"));
        save_runs(&tasks_root, "stopped", &[idea]);
        save_runs(&tasks_root, "stopped", &kept);
        let tasks = [task("orphan", 1, false), task("stopped", 1, false)];
        let (state, _) = FactoryState::load(data.path(), &tasks);
        let mut ids: Vec<&str> = state.runs.keys().map(String::as_str).collect();
        ids.sort();
        assert_eq!(ids, ["idea", "stopped", "stopped-item-01", "stopped-item-02"]);
        // Nothing of the orphans can start.
        let runs: Vec<CapRun> = state.runs.values().map(|l| (&l.run, &l.blueprint)).collect();
        assert!(queue_next(&runs, 3, &Default::default(), |_, _| None).is_empty());
        // On the board, which reads every file, the idea is what waits.
        let mut all = vec![waiting];
        all.extend(items);
        let refs: Vec<&Run> = all.iter().collect();
        assert_eq!(chain_current(&refs, refs.last().unwrap()).id, "idea");
        assert!(!chain_member_kept(&all[1], &all));
        // A split that failed to save removes what it wrote.
        let dir = tempfile::tempdir().unwrap();
        save_chain_items(dir.path(), &bp, &all[1..]).unwrap();
        let ids: Vec<String> = all[1..].iter().map(|r| r.id.clone()).collect();
        remove_chain_items(dir.path(), &ids);
        assert!(::factory::load_runs(dir.path()).is_empty());
        assert!(!dir.path().join("idea-item-01").exists());
    }

    #[cfg(unix)]
    #[test]
    fn removing_an_ideas_items_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        std::fs::create_dir(&runs).unwrap();
        // An item folder that is a link: the link goes, its target stays.
        std::fs::create_dir(elsewhere.path().join("kept")).unwrap();
        std::fs::write(elsewhere.path().join("kept").join("run.json"), "{}").unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("kept"), runs.join("idea-item-01")).unwrap();
        assert!(idea_item_ids_on_disk(&runs, "idea").is_empty(), "a link is not an item folder");
        remove_chain_items(&runs, &["idea-item-01".to_string()]);
        assert!(std::fs::symlink_metadata(runs.join("idea-item-01")).is_err());
        assert!(elsewhere.path().join("kept").join("run.json").exists());
        // A runs folder that is a link is neither listed nor emptied.
        std::fs::create_dir(elsewhere.path().join("idea-item-02")).unwrap();
        let linked = dir.path().join("linked-runs");
        std::os::unix::fs::symlink(elsewhere.path(), &linked).unwrap();
        assert!(idea_item_ids_on_disk(&linked, "idea").is_empty());
        remove_chain_items(&linked, &["idea-item-02".to_string()]);
        assert!(elsewhere.path().join("idea-item-02").exists());
    }

    #[test]
    fn a_split_removes_the_ideas_items_left_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let bp = Blueprint::builtin();
        // A split of 3 whose save a crash cut short, another idea's item,
        // and a run whose id only starts like the idea's.
        let (_, three) = split_chain(3);
        save_chain_items(dir.path(), &bp, &three).unwrap();
        let (_, mut other) = split_chain(1);
        other[0].parent = Some("other".into());
        other[0].id = item_run_id("other", 1);
        let mut lookalike = other[0].clone();
        lookalike.id = "idea-item-notes".into();
        save_chain_items(dir.path(), &bp, &[other[0].clone(), lookalike]).unwrap();
        assert_eq!(
            idea_item_ids_on_disk(dir.path(), "idea"),
            ["idea-item-01", "idea-item-02", "idea-item-03"]
        );
        // The plan is approved again, now with 2 items: only those 2 are
        // left, each leased here.
        let (_, two) = split_chain(2);
        let leases = write_split_items(dir.path(), "idea", &bp, &two).unwrap();
        assert_eq!(leases.len(), 2);
        let mut ids: Vec<String> = ::factory::load_runs(dir.path()).into_iter().map(|r| r.id).collect();
        ids.sort();
        assert_eq!(ids, ["idea-item-01", "idea-item-02", "idea-item-notes", "other-item-01"]);
        assert!(!dir.path().join("idea-item-03").exists());
        assert!(::factory::run_locked_elsewhere(dir.path(), "idea-item-01").unwrap());
    }

    #[test]
    fn an_idea_stopped_on_its_plans_approval_loses_its_items() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let bp = Blueprint::builtin();
        // Items a crashed split left, for an idea still awaiting approval.
        let (_, items) = split_chain(2);
        let mut idea = planned_idea(&bp, 2);
        assert!(awaits_split_approval(&idea, &bp));
        let runs_dir = ::factory::runs_dir(&tasks_root, "t");
        save_runs(&tasks_root, "t", &items);
        // Stop removes them before the stopped idea is saved: a stopped
        // idea keeps its items otherwise.
        assert_eq!(stop_run(&mut idea, &bp, &runs_dir, "3"), Step::Fail);
        assert!(idea.is_stopped());
        assert!(idea_item_ids_on_disk(&runs_dir, "idea").is_empty());
        save_runs(&tasks_root, "t", std::slice::from_ref(&idea));
        assert!(idea_was_split(&idea), "a stopped idea's items would be kept");
        let (state, _) = FactoryState::load(data.path(), &[task("t", 1, false)]);
        let ids: Vec<&str> = state.runs.keys().map(String::as_str).collect();
        assert_eq!(ids, ["idea"]);
        // Only an idea waiting on a split stage's approval.
        let (split, items) = split_chain(1);
        assert!(!awaits_split_approval(&split, &bp));
        assert!(!awaits_split_approval(&items[0], &bp));
    }

    #[test]
    fn mark_done_unsplit_idea_drops_items() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let bp = Blueprint::builtin();
        // Items a crashed split left, for an idea still awaiting approval.
        let (_, items) = split_chain(2);
        let mut idea = planned_idea(&bp, 2);
        let runs_dir = ::factory::runs_dir(&tasks_root, "t");
        save_runs(&tasks_root, "t", &items);
        assert_eq!(mark_done_run(&mut idea, &bp, &runs_dir, "3"), Step::Finish);
        assert_eq!(idea.state, RunState::Completed);
        assert!(idea.marked_done_at.is_some());
        assert!(idea_item_ids_on_disk(&runs_dir, "idea").is_empty());
        // Any other run keeps what is on disk.
        let (_, items) = split_chain(2);
        save_runs(&tasks_root, "t", &items);
        let (_, mut more) = split_chain(1);
        let mut item = more.remove(0);
        item.state = RunState::Running { stage: "implement".into() };
        assert_eq!(mark_done_run(&mut item, &bp, &runs_dir, "3"), Step::Finish);
        assert_eq!(idea_item_ids_on_disk(&runs_dir, "idea").len(), 2);
    }

    #[test]
    fn an_item_is_marked_done_only_in_its_turn_and_once_cut() {
        let (idea, mut items) = split_chain(3);
        // Item 1, queued and never started: item 2 would be cut from a
        // branch that was never made.
        assert!(matches!(items[0].state, RunState::Queued { .. }));
        assert!(!chain_allows_mark_done(&items[0], &items));
        // Once its branch is cut, it may be.
        items[0].cut_from = Some("abc".into());
        assert!(chain_allows_mark_done(&items[0], &items));
        // Item 2 while item 1 is still open: never, cut or not.
        items[1].cut_from = Some("def".into());
        assert!(!chain_allows_mark_done(&items[1], &items));
        // An attempt that opened its tab counts as cut too (a run saved
        // before cut points were kept).
        items[1].cut_from = None;
        items[0].state = RunState::Completed;
        assert!(!chain_allows_mark_done(&items[1], &items));
        let bp = Blueprint::builtin();
        items[1].state = RunState::Queued { since: "3".into() };
        assert!(matches!(items[1].dequeue(&bp, "3"), Step::Start { .. }));
        items[1].current_mut().unwrap().tab_id = Some(7);
        assert!(chain_allows_mark_done(&items[1], &items));
        // The last item, never started, once the ones before it completed:
        // nothing is cut from it.
        items[1].state = RunState::Completed;
        assert!(items[2].attempts.is_empty() && items[2].cut_from.is_none());
        assert!(chain_allows_mark_done(&items[2], &items));
        // A run that is not an item: always.
        assert!(chain_allows_mark_done(&idea, &items));
    }

    #[test]
    fn mark_done_item_lets_chain_continue() {
        let data = tempfile::tempdir().unwrap();
        let runs_dir = data.path().join("runs");
        let bp = Blueprint::builtin();
        let (mut idea, mut items) = split_chain(2);
        assert!(matches!(items[1].state, RunState::Held { on: 1 }));
        // Item 1 is stuck waiting on you; marked done, the next item is
        // released as after a normal completion.
        items[0].state = RunState::NeedsYou { stage: "implement".into(), question: "?".into() };
        assert_eq!(mark_done_run(&mut items[0], &bp, &runs_dir, "3"), Step::Finish);
        assert_eq!(
            ::factory::chain_advance(&mut items, "idea", 1, "4").as_deref(),
            Some(items[1].id.as_str())
        );
        assert!(matches!(items[1].state, RunState::Queued { .. }));
        // The last item marked done builds the chain, and a reload finds it
        // so too.
        assert_eq!(mark_done_run(&mut items[1], &bp, &runs_dir, "5"), Step::Finish);
        let refs: Vec<&Run> = items.iter().collect();
        assert!(chain_built(&idea, &refs));
        assert!(repair_chain(&mut idea, &mut items, "6"));
        assert_eq!(idea.state, RunState::Completed);
        assert!(idea.marked_done_at.is_none(), "the idea itself was built, not marked");
    }

    #[test]
    fn a_stopped_chain_whose_items_are_all_marked_done_is_done() {
        let bp = Blueprint::builtin();
        let (mut idea, mut items) = split_chain(2);
        assert!(idea.stop_idea(&mut items, &bp, "3"));
        assert!(!stopped_chain_done(&idea, &items));
        // Item 1 marked done: item 2 is still stopped, and Retry resumes it.
        assert_eq!(items[0].mark_done(&bp, "4"), Step::Finish);
        assert!(!stopped_chain_done(&idea, &items));
        // Item 2 too: nothing is left to build, and Retry would park.
        assert_eq!(items[1].mark_done(&bp, "5"), Step::Finish);
        assert!(stopped_chain_done(&idea, &items));
        assert_eq!(idea.clone().retry_idea(&mut items.clone(), &bp, None, "6"), Step::Park);
        // Only a stopped idea: a split one completes as its chain is built.
        let (split, mut built) = split_chain(1);
        built[0].mark_done(&bp, "4");
        assert!(!stopped_chain_done(&split, &built));
        assert!(!stopped_chain_done(&items[0], &items), "not an idea");
    }

    #[test]
    fn a_half_saved_stop_is_finished_on_load() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        let bp = Blueprint::builtin();
        // The idea was saved stopped; its items were not (item 1 queued,
        // item 2 held, item 3 held).
        let (mut idea, items) = split_chain(3);
        let mut stopped_items = items.clone();
        assert!(idea.stop_idea(&mut stopped_items, &bp, "3"));
        save_runs(&tasks_root, "t", std::slice::from_ref(&idea));
        save_runs(&tasks_root, "t", &items);
        let (state, _) = FactoryState::load(data.path(), &[task("t", 1, false)]);
        let on_disk = ::factory::load_runs(&::factory::runs_dir(&tasks_root, "t"));
        for k in 1..=3 {
            let id = item_run_id("idea", k);
            assert!(state.runs[&id].run.is_stopped(), "item {k} loaded stopped");
            let saved = on_disk.iter().find(|r| r.id == id).unwrap();
            assert!(saved.is_stopped(), "item {k} saved stopped");
        }
        // Nothing of the stopped chain starts.
        let runs: Vec<CapRun> = state.runs.values().map(|l| (&l.run, &l.blueprint)).collect();
        assert!(queue_next(&runs, 3, &Default::default(), |_, _| None).is_empty());
        // A stop saved whole needs nothing.
        assert!(!repair_stopped_chain(&idea, &mut stopped_items, &bp, "4"));
    }

    #[test]
    fn a_half_saved_transition_is_repaired_on_load() {
        let data = tempfile::tempdir().unwrap();
        let tasks_root = data.path().join("tasks");
        // Item 1 saved Completed, item 2 never saved as queued.
        let (idea, mut items) = split_chain(3);
        items[0].state = RunState::Completed;
        save_runs(&tasks_root, "release", &[idea]);
        save_runs(&tasks_root, "release", &items);
        // Every item saved Completed, the idea never saved as built.
        let (mut built, mut done) = split_chain(2);
        built.id = "built".into();
        for item in &mut done {
            item.parent = Some("built".into());
            item.id = item.id.replace("idea", "built");
            item.state = RunState::Completed;
        }
        save_runs(&tasks_root, "built", &[built]);
        save_runs(&tasks_root, "built", &done);
        let tasks = [task("release", 1, false), task("built", 1, false)];
        let (state, _) = FactoryState::load(data.path(), &tasks);
        assert!(matches!(
            state.runs["idea-item-02"].run.state,
            RunState::Queued { .. }
        ));
        assert_eq!(state.runs["idea-item-03"].run.state, RunState::Held { on: 2 });
        assert_eq!(state.runs["idea"].run.state, RunState::Split { items: 3 });
        assert_eq!(state.runs["built"].run.state, RunState::Completed);
        // The repairs were saved.
        let on_disk = ::factory::load_runs(&::factory::runs_dir(&tasks_root, "release"));
        let item2 = on_disk.iter().find(|r| r.id == "idea-item-02").unwrap();
        assert!(matches!(item2.state, RunState::Queued { .. }));
        let on_disk = ::factory::load_runs(&::factory::runs_dir(&tasks_root, "built"));
        let idea = on_disk.iter().find(|r| r.id == "built").unwrap();
        assert_eq!(idea.state, RunState::Completed);
        // A chain saved whole needs nothing.
        let (mut idea, mut items) = split_chain(2);
        assert!(!repair_chain(&mut idea, &mut items, "3"));
    }

    #[test]
    fn a_building_chain_refuses_the_push_button() {
        let (mut idea, mut items) = split_chain(2);
        let refs = |idea: &Run, items: &[Run]| -> Vec<Run> {
            std::iter::once(idea.clone()).chain(items.iter().cloned()).collect()
        };
        let building = |runs: &[Run]| {
            let refs: Vec<&Run> = runs.iter().collect();
            chain_building(&refs, "t1")
        };
        assert!(building(&refs(&idea, &items)));
        assert!(!building(&refs(&idea, &items)[1..]), "no idea, no chain");
        // Another task's chain does not hold this one's button.
        let other: Vec<Run> = refs(&idea, &items);
        let other_refs: Vec<&Run> = other.iter().collect();
        assert!(!chain_building(&other_refs, "t2"));
        // Stopped with its items: still the factory's, as the worktree may
        // be on an item's branch and Retry builds on.
        let bp = Blueprint::builtin();
        let (mut stopped, mut rest) = split_chain(2);
        assert!(stopped.stop_idea(&mut rest, &bp, "3"));
        assert!(building(&refs(&stopped, &rest)));
        // Stopped on its plan's approval, never split: the owner's.
        let mut unsplit = planned_idea(&bp, 2);
        unsplit.stop(&bp, "3");
        assert!(idea_was_split(&unsplit));
        assert!(!building(&refs(&unsplit, &[])));
        // Built: the button is the owner's again.
        for item in &mut items {
            item.state = RunState::Completed;
        }
        assert!(!building(&refs(&idea, &items)));
        idea.state = RunState::Completed;
        assert!(!building(&refs(&idea, &items)));
        assert_eq!(
            CHAIN_PUSH_NOTE,
            "the factory pushes this task's branches while it builds its stack"
        );
    }

    /// A held Request to PR run at `PR #212`, rated high with its proof
    /// attached.
    fn held_run() -> Run {
        use crate::workspace::factory_board::tests::{UI_WORKS, verified_run};
        let mut verify = UI_WORKS.to_vec();
        verify.push(("risk", "high"));
        let mut r = verified_run(&verify, &[("attached", "1"), ("note", ::factory::HOLD_RISK_HIGH)]);
        r.held = Some(::factory::HOLD_RISK_HIGH.into());
        r
    }

    fn handoff_output(r: &Run, key: &str) -> Option<serde_json::Value> {
        match &r.attempts.last()?.result {
            Some(::factory::StageResult::Done { outputs, .. }) => outputs.get(key).cloned(),
            _ => None,
        }
    }

    #[test]
    fn mark_ready_releases_the_hold() {
        let bp = Blueprint::builtin();
        let mut r = held_run();
        assert!(mark_held_ready(&mut r, &bp));
        assert_eq!(r.held, None);
        assert_eq!(r.state, RunState::Completed);
        assert_eq!(handoff_output(&r, "pr"), Some(serde_json::json!("ready")));
        assert_eq!(handoff_output(&r, "note"), Some(serde_json::json!("marked ready by you")));
        assert_eq!(
            crate::workspace::factory_board::tests::full_line(&bp, &r),
            "PR #212 ready · risk high · proof ✓"
        );
        assert_eq!(factory_board::group_of(&r), factory_board::Group::Done);
        // Not held (any more): nothing changes.
        let before = r.clone();
        assert!(!mark_held_ready(&mut r, &bp));
        assert_eq!(r, before);
    }

    #[test]
    fn dismiss_keeps_the_draft() {
        let bp = Blueprint::builtin();
        let mut r = held_run();
        r.release_hold();
        assert_eq!(r.held, None);
        assert_eq!(handoff_output(&r, "pr"), Some(serde_json::json!("draft")));
        assert_eq!(
            crate::workspace::factory_board::tests::full_line(&bp, &r),
            "PR #212 draft · risk high · proof ✓"
        );
        assert_eq!(factory_board::group_of(&r), factory_board::Group::Done);
    }

    #[test]
    fn retry_on_a_held_item_waits_for_the_chain() {
        let bp = Blueprint::builtin();
        let mut one = held_run();
        (one.id, one.parent, one.item) = ("one".into(), Some("idea".into()), Some(1));
        let mut two = crate::workspace::factory_board::tests::run("two", "1", RunState::Completed);
        (two.parent, two.item) = (Some("idea".into()), Some(2));
        let blocked = |two: &Run| held_retry_blocked(&[&one, two], &one);
        let building = [
            RunState::Running { stage: "implement".into() },
            RunState::Queued { since: "1".into() },
            RunState::AwaitingApproval { stage: "spec".into() },
            RunState::NeedsYou { stage: "implement".into(), question: "q".into() },
            RunState::Limited { stage: "implement".into(), agent: "claude".into(), until: "x".into() },
        ];
        for state in building {
            two.state = state.clone();
            assert_eq!(blocked(&two), Some(HELD_RETRY_TIP), "{state:?}");
        }
        assert_eq!(HELD_RETRY_TIP, "A run of this idea is building; Retry once it stops");
        // Done, failed or held back: nothing builds.
        for state in [
            RunState::Completed,
            RunState::Failed { stage: "implement".into(), reason: "x".into() },
            RunState::Held { on: 1 },
        ] {
            two.state = state.clone();
            assert_eq!(blocked(&two), None, "{state:?}");
        }
        // Another idea's item building, or a run that is no item: no wait.
        two.state = RunState::Running { stage: "implement".into() };
        two.parent = Some("other".into());
        assert_eq!(blocked(&two), None);
        let mut lone = held_run();
        lone.id = "lone".into();
        assert_eq!(held_retry_blocked(&[&lone, &two], &lone), None);
        // Once it may: the hold is cleared and verify runs again.
        let step = one.retry_held(&bp, "9");
        assert_eq!(step, Step::Start { stage: "verify".into(), attempt: 2 });
        assert_eq!(one.held, None);
        assert_eq!(one.state, RunState::Running { stage: "verify".into() });
    }

    #[test]
    fn a_ready_pr_run_reads_proof_from_create_pr_and_marks_the_handoff() {
        use crate::workspace::factory_board::tests::{UI_WORKS, attempt, done, full_line, run};
        let bp = ready_pr();
        let url = "https://github.com/o/r/pull/212";
        let mut verify = UI_WORKS.to_vec();
        verify.push(("risk", "high"));
        let held = |attached: &str| {
            let mut r = run("r", "1", RunState::Completed);
            r.attempts.push(attempt("verify", "1", done("sync_base", &verify)));
            r.attempts.push(attempt("sync_base", "2", done("create_pr", &[])));
            r.attempts.push(attempt(
                "create_pr",
                "3",
                done("monitor_ci", &[("pr_url", url), ("pr", "draft"), ("attached", attached)]),
            ));
            r.attempts.push(attempt("monitor_ci", "4", done("handoff", &[("ci", "pass")])));
            r.attempts.push(attempt(
                "handoff",
                "5",
                done("end", &[("pr_url", url), ("pr", "draft"), ("note", ::factory::HOLD_RISK_HIGH)]),
            ));
            r.held = Some(::factory::HOLD_RISK_HIGH.into());
            r
        };
        // The handoff records no `attached`: create_pr's count is read.
        assert_eq!(full_line(&bp, &held("2")), "Merge risk high · risk high · proof ✓");
        assert_eq!(full_line(&bp, &held("0")), "Merge risk high · risk high · no proof");
        // Mark ready rewrites the handoff's record, not create_pr's.
        let mut r = held("2");
        assert!(mark_held_ready(&mut r, &bp));
        let output = |i: usize, key: &str| match &r.attempts[i].result {
            Some(::factory::StageResult::Done { outputs, .. }) => outputs.get(key).cloned(),
            _ => None,
        };
        assert_eq!(output(4, "pr"), Some(serde_json::json!("ready")));
        assert_eq!(output(4, "note"), Some(serde_json::json!(MARKED_READY_NOTE)));
        assert_eq!(output(2, "pr"), Some(serde_json::json!("draft")));
        assert_eq!(output(2, "note"), None);
        assert_eq!(full_line(&bp, &r), "PR #212 ready · risk high · proof ✓");
    }

    #[test]
    fn proof_is_current_until_a_later_verify_starts() {
        use crate::workspace::factory_board::tests::{attempt, run};
        let mut one = run("one", "1", RunState::Completed);
        one.attempts.push(attempt("implement", "100", None));
        one.attempts.push(attempt("verify", "200", None));
        one.attempts.push(attempt("handoff", "300", None));
        let mut two = run("two", "1", RunState::Running { stage: "implement".into() });
        two.attempts.push(attempt("implement", "400", None));
        assert!(proof_is_current(&[&one, &two], &one, 1, "verify"));
        // Item 2's verify started later: its files may be in the folder.
        two.attempts.push(attempt("verify", "500", None));
        assert!(!proof_is_current(&[&one, &two], &one, 1, "verify"));
        // An earlier verify elsewhere doesn't count.
        two.attempts[1].started_at = "150".into();
        assert!(proof_is_current(&[&one, &two], &one, 1, "verify"));
        // A later verify attempt of the same run (a Retry) does.
        one.attempts.push(attempt("verify", "600", None));
        assert!(!proof_is_current(&[&one, &two], &one, 1, "verify"));
        one.attempts.pop();
        // A stamp that does not read counts as later.
        two.attempts[1].started_at = "soon".into();
        assert!(!proof_is_current(&[&one, &two], &one, 1, "verify"));
    }

    #[test]
    fn the_verify_record_reads_its_proof_skill_and_gotchas() {
        let wt = tempfile::tempdir().unwrap();
        let proof = wt.path().join(".harness").join("proof");
        std::fs::create_dir_all(&proof).unwrap();
        std::fs::write(proof.join("a.png"), b"png").unwrap();
        std::fs::write(proof.join("b.mp4"), b"mp4").unwrap();
        std::fs::write(wt.path().join("x.command"), b"sh").unwrap();
        let mut outputs = BTreeMap::new();
        outputs.insert(
            "proof".to_string(),
            serde_json::json!([
                {"path": ".harness/proof/a.png", "caption": "The toolbar"},
                {"path": ".harness/proof/b.mp4", "caption": "A click"},
                {"path": "x.command", "caption": "not proof"},
                {"path": ".harness/proof/gone.png", "caption": "Gone"},
                {"path": ".harness/proof/gone.png", "caption": "Gone again"},
            ]),
        );
        let outcome = ::factory::verify_outcome(&outputs);
        let names = |current: bool| -> Vec<(String, bool, bool)> {
            shown_proof(wt.path(), &outcome, current)
                .iter()
                .map(|p| (p.caption.clone(), p.video, p.path.as_ref().is_some_and(|f| f.is_file())))
                .collect()
        };
        let gone = ("Gone".to_string(), false, false);
        assert_eq!(
            names(true),
            [("The toolbar".to_string(), false, true), ("A click".to_string(), true, true), gone.clone()]
        );
        // A later verify may have replaced the files: captions alone.
        assert_eq!(
            names(false),
            [("The toolbar".to_string(), false, false), ("A click".to_string(), true, false), gone.clone()]
        );
        // A later verify cleared the folder: the gone file keeps its caption.
        std::fs::remove_file(proof.join("a.png")).unwrap();
        assert_eq!(
            names(true),
            [("The toolbar".to_string(), false, false), ("A click".to_string(), true, true), gone]
        );
        // The skill: none yet; the kept one; the repo's own first.
        let store = tempfile::tempdir().unwrap();
        assert_eq!(record_skill(wt.path(), store.path(), Some("k")), None);
        let kept = store.path().join("k").join("verify").join("SKILL.md");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "# skill").unwrap();
        assert_eq!(record_skill(wt.path(), store.path(), Some("k")), Some((kept, true)));
        assert_eq!(record_skill(wt.path(), store.path(), None), None);
        let own = wt.path().join(".claude").join("skills").join("verification").join("SKILL.md");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "# own").unwrap();
        assert_eq!(record_skill(wt.path(), store.path(), Some("k")), Some((own, false)));
        // The gotchas the app added, as a list or as text holding one.
        let mut a = crate::workspace::factory_board::tests::attempt(
            "verify",
            "1",
            Some(::factory::StageResult::Done {
                next: None,
                outputs: [("gotchas_added".to_string(), serde_json::json!(["Run npm i first", " "]))].into(),
            }),
        );
        assert_eq!(gotchas_added(&a), ["Run npm i first"]);
        a.result = crate::workspace::factory_board::tests::done("x", &[("gotchas_added", r#"["Port 5173"]"#)]);
        assert_eq!(gotchas_added(&a), ["Port 5173"]);
        a.result = None;
        assert!(gotchas_added(&a).is_empty());
        assert_eq!(skill_deleted_dir(Path::new("d")), Path::new("d").join("factory").join("deleted"));
    }
}
