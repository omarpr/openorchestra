//! Task environments (milestone 1, OO-1): a running copy of a member
//! project, started by its start script in the foreground of a Start tab on
//! the task, tracked by a record that outlives the script.
//!
//! The rules live in the headless `task-env` crate; this file wires them to
//! the app: Start, Stop, Redeploy, Show output, Open, Copy link, Retry and
//! Dismiss; the poll that keeps every state current; the auto-starts that
//! wait for a task's setup; and the Start tab itself, a tmux session made
//! headless and then attached like any restored tab.
//!
//! Nothing here blocks the UI thread on a script or tmux: those run in
//! background tasks, and render reads what the poll last saw. Each
//! environment has a gate ([`task_env::Gate`], shared with the other
//! instance through a lock file): a Start takes it before it publishes its
//! launch and holds it while it sets up its session, and a stop holds it
//! while it runs, so the two never overlap. Every record change is a store
//! transaction ([`EnvStore::update`]), so the Dev and release apps never
//! undo each other's.
//!
//! A launch is known by its Start tab's id. A stop, a poll result or a
//! launch's end that is about another launch than the record's current one
//! changes nothing.

use super::*;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use task_env::{
    EnvFiles, EnvRecord, EnvSettings, EnvState, EnvStore, Gate, GateHold, Mark, Outcome, Report,
    Script,
};
use worktrees::{HookEnv, HooksConfig, HooksError, ScriptBytes};

/// How many log lines Show output shows when the Start tab is gone.
const OUTPUT_LINES: usize = 40;
/// How long a Start may take to write its runner's pid before the poll
/// judges it like any other record.
const LAUNCH_GRACE: Duration = Duration::from_secs(15);
/// How often the poll runs while anything is open or waiting.
const POLL_EVERY: Duration = Duration::from_secs(2);
/// How often it runs otherwise, for another instance's environments when
/// no file event says so (the watcher could not start, or missed one).
const IDLE_POLL_EVERY: Duration = Duration::from_secs(10);
/// How long a stop waits for a Start still setting up its session.
const GATE_WAIT: Duration = Duration::from_secs(60);

/// What the poll last saw of one open record's start script.
#[derive(Debug, Clone, Default)]
pub(crate) struct Live {
    pub runner_alive: bool,
    pub exit: Option<i32>,
    pub report: Report,
    pub port_answers: bool,
}

/// Environments to start once a new or restored task's setup ends.
#[derive(Debug, Clone)]
pub(crate) struct PendingAutoStart {
    pub task_id: String,
    /// This wait's number: a poll result is applied only to the wait it
    /// read the file for, never to a later setup of the same task.
    pub attempt: u64,
    pub repos: Vec<String>,
    pub done_file: PathBuf,
}

/// Which launch of which environment a stop was for: its record's name
/// and the Start tab (pane and id) of that launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StopKey {
    pub name: String,
    pub pane_key: String,
    pub tab_id: u64,
}

/// One environment's stop: its stop copy, then its Start tab's session
/// (and any an interrupted Redeploy left), ended exactly and confirmed
/// gone. Captured up front, so the background half never touches the
/// workspace.
///
/// Clones share one run: the first [`Self::run`] runs it and any other
/// waits for that result. A Stop pressed before an archive is the archive's
/// stop too, so the archive goes on only once it has ended.
#[derive(Debug, Clone)]
pub(crate) struct EnvStopJob {
    pub key: StopKey,
    data_dir: PathBuf,
    files: EnvFiles,
    gate: Gate,
    /// An archive's or removal's stop: it stops whatever launch is open
    /// when it runs, as a Start that failed may have put the one before
    /// back. Else only its own launch.
    any_launch: bool,
    launcher: fn(&str) -> (String, Vec<String>),
    end_session: fn(&str) -> Result<(), String>,
    result: Arc<OnceLock<StopResult>>,
    /// The launch (tab id) the run found open and stopped, or tried to:
    /// with `any_launch`, not always `key`'s.
    stopped: Arc<OnceLock<u64>>,
    /// An archive's stop that shares a Stop of one launch: run when that
    /// finds its launch no longer open, so a launch put back meanwhile is
    /// still stopped. Not shared with the clones it was made from.
    fallback: Option<Box<EnvStopJob>>,
}

/// How a stop went: `Ok(true)` when it stopped a launch and closed its
/// record, `Ok(false)` when there was nothing of its launch left to stop.
pub(crate) type StopResult = Result<bool, String>;

impl EnvStopJob {
    /// A stop of `rec`'s current launch (with `any_launch`, of the one
    /// open when it runs).
    fn new(data_dir: &Path, rec: &EnvRecord, gate: Gate, any_launch: bool) -> Self {
        EnvStopJob {
            key: StopKey {
                name: rec.name.clone(),
                pane_key: rec.pane_key.clone(),
                tab_id: rec.tab_id,
            },
            data_dir: data_dir.to_path_buf(),
            files: EnvFiles::new(data_dir, &rec.name),
            gate,
            any_launch,
            launcher: worktrees::interactive_login_command,
            end_session: crate::tmux::kill_session_exact,
            result: Arc::default(),
            stopped: Arc::default(),
            fallback: None,
        }
    }

    /// This job, shared with a Stop of one launch, as an archive's or
    /// removal's: should that Stop find its launch no longer open (a
    /// failed Redeploy put the one before back), it then stops the launch
    /// open as it runs. A Stop that closed the record leaves it nothing.
    fn for_end(&self) -> Self {
        let mut job = self.clone();
        if !self.any_launch {
            let mut fallback = self.clone();
            fallback.any_launch = true;
            fallback.result = Arc::default();
            fallback.stopped = Arc::default();
            job.fallback = Some(Box::new(fallback));
        }
        job
    }

    /// The launch its result is about: the one the run found open, else
    /// its own (it never got to read the record, or found nothing).
    pub(crate) fn launch(&self) -> u64 {
        self.fallback
            .as_ref()
            .and_then(|f| f.stopped.get())
            .or(self.stopped.get())
            .copied()
            .unwrap_or(self.key.tab_id)
    }

    /// Run the stop, or wait for the run a clone started. Blocking: run
    /// off-thread. It first waits for a Start still setting up the session
    /// (in this instance or the other), then checks, holding the gate, that
    /// the record is still open on this launch. One closed meanwhile, or
    /// taken over by a newer launch (which ended this one's session as it
    /// started), leaves nothing of this launch to stop: `Ok(false)`, and
    /// the completion changes nothing.
    ///
    /// A stop that succeeds closes the record before it lets go of the
    /// gate, so a stop of the same launch the other instance was waiting
    /// to run finds it closed and runs nothing again. An end's job that
    /// shares a Stop then runs its fallback ([`Self::for_end`]).
    pub(crate) fn run(&self) -> StopResult {
        let result = self.run_once();
        match &self.fallback {
            Some(fallback) if result == Ok(false) => fallback.run(),
            _ => result,
        }
    }

    fn run_once(&self) -> StopResult {
        self.result
            .get_or_init(|| {
                let Some(_hold) = self.gate.hold(GATE_WAIT) else {
                    return Err("another Start or stop of it is still running".into());
                };
                let mut store = EnvStore::load_strict(&self.data_dir)
                    .map_err(|e| format!("its record could not be read: {e}"))?;
                let Some(rec) = store
                    .get(&self.key.name)
                    .filter(|r| r.open && (self.any_launch || r.tab_id == self.key.tab_id))
                    .cloned()
                else {
                    return Ok(false);
                };
                let _ = self.stopped.set(rec.tab_id);
                // The copy there is this launch's once it is committed; until
                // then it is the launch before's, for the backend that made.
                let has_copy = self.files.stop_script().exists()
                    || (rec.has_stop_copy && self.files.is_launch(rec.tab_id));
                let stopped = task_env::run_stop(
                    &self.files,
                    has_copy,
                    &rec.worktree,
                    &rec.env,
                    task_env::STOP_TIMEOUT,
                    self.launcher,
                );
                // The Start tabs end either way. Without a stop script that
                // is the whole cleanup, so each must be gone to count.
                let mut errors: Vec<String> = stopped.err().into_iter().collect();
                for session in record_sessions(&rec) {
                    if let Err(e) = (self.end_session)(&session) {
                        errors.push(e);
                    }
                }
                if !errors.is_empty() {
                    return Err(errors.join("\n"));
                }
                // Closed while the gate is held. Should the save fail, the
                // completion closes it ([`HarnessWorkspace::env_stop_done`]).
                let closed = store.update(|s| {
                    if let Some(r) = s.get_mut(&rec.name).filter(|r| r.open && r.tab_id == rec.tab_id) {
                        close_stopped(r);
                    }
                });
                if let Err(e) = closed {
                    log::warn!("environment {}: could not save its stop yet: {e}", rec.name);
                }
                Ok(true)
            })
            .clone()
    }
}

/// Close `r` after a stop that succeeded.
fn close_stopped(r: &mut EnvRecord) {
    r.open = false;
    r.outcome = Some(Outcome::Stopped);
    r.last_stop_error = None;
    r.retiring.clear();
}

/// Every Start tab session `rec` may still have: its current one and those
/// of launches it replaced but has not seen end.
pub(crate) fn record_sessions(rec: &EnvRecord) -> Vec<String> {
    let mut sessions = vec![crate::tmux::session_name(&rec.pane_key, rec.tab_id)];
    for s in &rec.retiring {
        if !sessions.contains(s) {
            sessions.push(s.clone());
        }
    }
    sessions
}

/// Whether a launch with no files of its own yet (`!current`) is still in
/// its grace: Starting. Once its grace has run out, it is Left running
/// until a launch with its own files is seen or a new one starts; the grace
/// is never armed again for the same launch (`tab_id`).
pub(crate) fn launch_grace(
    launching: &mut HashMap<String, Instant>,
    spent: &mut HashMap<String, u64>,
    name: &str,
    tab_id: u64,
    now: Instant,
) -> bool {
    if spent.get(name) == Some(&tab_id) {
        launching.remove(name);
        return false;
    }
    let at = *launching.entry(name.to_string()).or_insert(now);
    if now.saturating_duration_since(at) <= LAUNCH_GRACE {
        return true;
    }
    launching.remove(name);
    spent.insert(name.to_string(), tab_id);
    false
}

/// Ask to approve `approval` before starting `repo` on `task_id`. A Start
/// prompt for the same task (and the same kind of start), open or
/// `waiting`, asks about this repo too: approving it starts each, after
/// checking each one's approval again. Any other Start waits behind the
/// prompt open, rather than replacing it, and is shown once that one is
/// answered ([`next_prompt`]).
pub(crate) fn ask_to_start(
    prompt: &mut Option<HookTrustPrompt>,
    waiting: &mut Vec<HookTrustPrompt>,
    approval: HookApproval,
    task_id: &str,
    repo: &str,
    redeploy: bool,
    auto: bool,
) {
    let joins = |p: &HookTrustPrompt| {
        matches!(&p.then, AfterTrust::Start { task_id: t, redeploy: r, auto: a, .. }
            if t == task_id && *r == redeploy && *a == auto)
    };
    let same = match prompt.as_mut().filter(|p| joins(p)) {
        Some(p) => Some(p),
        None => waiting.iter_mut().find(|p| joins(p)),
    };
    if let Some(HookTrustPrompt {
        repos,
        then: AfterTrust::Start { repos: starts, .. },
    }) = same
    {
        if !starts.iter().any(|s| s == repo) {
            starts.push(repo.to_string());
        }
        if !repos.iter().any(|x| x.key == approval.key) {
            repos.push(approval);
        }
        return;
    }
    let new = HookTrustPrompt {
        repos: vec![approval],
        then: AfterTrust::Start {
            task_id: task_id.to_string(),
            repos: vec![repo.to_string()],
            redeploy,
            auto,
        },
    };
    match prompt {
        Some(_) => waiting.push(new),
        None => *prompt = Some(new),
    }
}

/// The prompt answered: the next Start waiting for approval, if any.
pub(crate) fn next_prompt(prompt: &mut Option<HookTrustPrompt>, waiting: &mut Vec<HookTrustPrompt>) {
    if prompt.is_none() && !waiting.is_empty() {
        *prompt = Some(waiting.remove(0));
    }
}

/// Show a setup's approval `setup` now: it replaces an older setup's, as
/// the selection's setup is what it runs, but a Start waiting on the
/// prompt it covers is shown after it.
pub(crate) fn ask_for_setup(
    prompt: &mut Option<HookTrustPrompt>,
    waiting: &mut Vec<HookTrustPrompt>,
    setup: HookTrustPrompt,
) {
    if let Some(old) = prompt.replace(setup)
        && matches!(old.then, AfterTrust::Start { .. })
    {
        waiting.insert(0, old);
    }
}

/// Whether a Start is refused for the record as the store has it now: an
/// auto-start never starts over an open one (a Redeploy nobody asked for).
pub(crate) fn auto_start_refused(auto: bool, current: Option<&EnvRecord>) -> bool {
    auto && current.is_some_and(|r| r.open)
}

/// The wait `attempt` of `task_id`, if it is still waiting.
pub(crate) fn pending_attempt<'a>(
    pending: &'a [PendingAutoStart],
    task_id: &str,
    attempt: u64,
) -> Option<&'a PendingAutoStart> {
    pending.iter().find(|p| p.task_id == task_id && p.attempt == attempt)
}

/// A Start pressed for `repo` on `task_id`: it no longer waits for setup to
/// start with the task.
pub(crate) fn consume_pending(pending: &mut Vec<PendingAutoStart>, task_id: &str, repo: &str) {
    for p in pending.iter_mut().filter(|p| p.task_id == task_id) {
        p.repos.retain(|r| r != repo);
    }
    pending.retain(|p| !p.repos.is_empty());
}

/// The workspace's environments.
pub(crate) struct Envs {
    data_dir: PathBuf,
    pub store: EnvStore,
    pub settings: EnvSettings,
    /// Bumped by each switch toggle: a poll that read the settings before
    /// it does not put the old value back on screen.
    settings_gen: u64,
    /// Bumped by each Save or Remove in Settings > Environments: a poll
    /// that read the machine before it does not put the old one back.
    machine_gen: u64,
    watcher: Option<task_env::EnvWatcher>,
    pub live: HashMap<String, Live>,
    /// Stops in flight, by name (the record shows Stopping).
    pub stops: HashMap<String, EnvStopJob>,
    /// Each environment's gate, by name.
    gates: HashMap<String, Gate>,
    pub launching: HashMap<String, Instant>,
    /// The launch (tab id) whose grace ran out with no files of its own,
    /// by name: it shows Left running, and its grace is not armed again.
    grace_spent: HashMap<String, u64>,
    /// The store read error last shown, so it is shown once.
    store_error: Option<String>,
    pub pending: Vec<PendingAutoStart>,
    /// The last [`PendingAutoStart::attempt`] handed out.
    attempts: u64,
    /// Tasks whose archive or removal ended but whose ending mark could
    /// not be cleared: retried each tick until it is.
    unclear_ending: Vec<String>,
    /// Rows whose Show output is expanded, with the text shown.
    pub output: HashMap<String, String>,
    /// A per-row note the app adds (a busy port), until the next Start.
    pub notes: HashMap<String, String>,
    /// Which projects have a start script (refreshed by the poll).
    pub has_start: HashMap<String, bool>,
    /// Which member worktrees of the selected task have a compose file at
    /// their root (refreshed by the poll), for the built-in backend.
    pub has_compose: HashMap<PathBuf, bool>,
    /// The machine saved in Settings > Environments, as the poll last read
    /// it (a Start reads it again).
    pub machine: Option<task_env::Machine>,
    /// The Left running entry whose Dismiss is being confirmed: its name
    /// and the launch (tab id) shown when Dismiss was first clicked. A row
    /// that has since moved to another launch is no longer confirming.
    pub confirm_dismiss: Option<(String, u64)>,
    polling: bool,
    last_poll: Option<Instant>,
}

impl Envs {
    /// The machine Settings > Environments just saved or removed, shown
    /// at once instead of at the next poll.
    pub(crate) fn set_machine(&mut self, machine: Option<task_env::Machine>) {
        self.machine = machine;
        self.machine_gen += 1;
    }

    pub(crate) fn new(data_dir: &Path) -> Self {
        let watcher = task_env::EnvWatcher::new(&task_env::env_root(data_dir))
            .map_err(|e| log::warn!("environments: no file watch ({e}); polling only"))
            .ok();
        let store = EnvStore::load(data_dir);
        // Until the first poll has looked, an open record is not known to
        // be left running: it shows Starting, not a red flash.
        let launching = store
            .records
            .iter()
            .filter(|r| r.open)
            .map(|r| (r.name.clone(), Instant::now()))
            .collect();
        Envs {
            data_dir: data_dir.to_path_buf(),
            store,
            settings: EnvSettings::load(data_dir),
            settings_gen: 0,
            machine_gen: 0,
            watcher,
            live: HashMap::new(),
            stops: HashMap::new(),
            gates: HashMap::new(),
            launching,
            grace_spent: HashMap::new(),
            store_error: None,
            pending: Vec::new(),
            attempts: 0,
            unclear_ending: Vec::new(),
            output: HashMap::new(),
            notes: HashMap::new(),
            has_start: HashMap::new(),
            has_compose: HashMap::new(),
            machine: None,
            confirm_dismiss: None,
            polling: false,
            last_poll: None,
        }
    }

    /// `name`'s gate, shared with the other instance.
    fn gate(&mut self, name: &str) -> Gate {
        gate_of(&mut self.gates, &self.data_dir, name)
    }

    /// Whether a Start or a stop of `name` is in flight.
    pub(crate) fn busy(&self, name: &str) -> bool {
        self.stops.contains_key(name) || self.gates.get(name).is_some_and(Gate::is_held)
    }

    /// The state `rec` shows now.
    pub(crate) fn state(&self, rec: &EnvRecord) -> EnvState {
        let live = self.live.get(&rec.name);
        task_env::state(&task_env::StateInput {
            open: rec.open,
            outcome: rec.outcome,
            stopping: self.stops.contains_key(&rec.name),
            launching: self.launching.contains_key(&rec.name),
            runner_alive: live.is_some_and(|l| l.runner_alive),
            exit: live.and_then(|l| l.exit),
            report: Some(live.map_or(&rec.last_report, |l| &l.report)),
            port_answers: live.is_some_and(|l| l.port_answers),
            last_stop_failed: rec.last_stop_error.is_some(),
        })
    }

    /// Whether tmux session `name` is (or was) an environment's Start tab.
    pub(crate) fn is_start_session(&self, name: &str) -> bool {
        self.store
            .records
            .iter()
            .any(|r| record_sessions(r).iter().any(|s| s == name))
    }

    /// The report `rec` shows: the poll's, or the last one saved.
    pub(crate) fn report<'a>(&'a self, rec: &'a EnvRecord) -> &'a Report {
        self.live.get(&rec.name).map_or(&rec.last_report, |l| &l.report)
    }

}

/// `task_id` is being archived or removed: mark it ending and return its
/// open records, both from the file as it is now, in one transaction. An
/// error when the file cannot be read.
fn end_snapshot(store: &mut EnvStore, task_id: &str) -> std::io::Result<Vec<EnvRecord>> {
    store.update(|s| {
        s.mark_ending(task_id);
        s.open_for_task(task_id).cloned().collect()
    })
}

/// The closed `(name, task id)` records whose task `exists` no longer has.
fn forgettable(
    candidates: Vec<(String, String)>,
    exists: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    candidates.into_iter().filter(|(_, task)| !exists(task)).collect()
}

/// Inside a store transaction: forget each `(name, task id)` in `gone`
/// whose record is still that task's and still closed, with its port and
/// folder. The folder goes under the store lock, so a Start that reuses
/// the name (it takes the same lock) cannot lose its new folder to this.
/// Returns the names forgotten.
fn forget_in(s: &mut EnvStore, data_dir: &Path, gone: &[(String, String)]) -> Vec<String> {
    let mut names = Vec::new();
    for (name, task) in gone {
        if !s.get(name).is_some_and(|r| !r.open && r.task_id == *task) {
            continue;
        }
        s.remove(name);
        if let Err(e) = EnvFiles::new(data_dir, name).remove() {
            log::warn!("could not remove environment folder {name}: {e}");
        }
        names.push(name.clone());
    }
    names
}

/// `name`'s gate in `gates`, made shared on first use.
fn gate_of(gates: &mut HashMap<String, Gate>, data_dir: &Path, name: &str) -> Gate {
    gates
        .entry(name.to_string())
        .or_insert_with(|| Gate::shared(data_dir, name))
        .clone()
}

/// The link a row shows: the reported `url`, else the reserved port once it
/// answers (only while running). None while Disconnected: the tunnel is
/// down, so the link would not open.
pub(crate) fn env_link(rec: &EnvRecord, report: &Report, state: EnvState) -> Option<String> {
    if state == EnvState::Disconnected {
        return None;
    }
    report.url.clone().or_else(|| {
        (state == EnvState::Running).then(|| format!("http://localhost:{}", rec.port))
    })
}

/// The link an environment's **Open** opens: `link` only when it is a web
/// page ([`super::factory_board::link_opens`]). A start script's report
/// sets it, so any other link is shown and copied but never opened.
pub(crate) fn openable_env_link(link: &str) -> Option<&str> {
    Some(link).filter(|l| super::factory_board::link_opens(l))
}

/// "expires in 5h", "expires in 12m", "expired", for `expires` at `now`
/// (epoch seconds).
pub(crate) fn expires_text(expires: u64, now: u64) -> String {
    if expires <= now {
        return "expired".into();
    }
    let left = expires - now;
    if left >= 86_400 {
        format!("expires in {}d", left / 86_400)
    } else if left >= 3_600 {
        format!("expires in {}h", left / 3_600)
    } else {
        format!("expires in {}m", (left / 60).max(1))
    }
}

/// The Environment rail icon's tooltip: how many of the selection's
/// environments are running, disconnected or failed, and how many are left
/// running (the selection's and those from removed tasks).
pub(crate) fn rail_tip(running: usize, disconnected: usize, failed: usize, left: usize) -> String {
    let parts: Vec<String> = [
        (running, "running"),
        (disconnected, "disconnected"),
        (failed, "failed"),
        (left, "left running"),
    ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    if parts.is_empty() {
        "Environment".into()
    } else {
        format!("Environment \u{b7} {}", parts.join(", "))
    }
}

/// "No start script: web, api", for the members without one.
pub(crate) fn no_start_line(repos: &[String]) -> Option<String> {
    (!repos.is_empty()).then(|| format!("No start script: {}", repos.join(", ")))
}

/// The Start tab's title: `Environment`, or `Environment: <repo>` in a task
/// with several members.
pub(crate) fn start_tab_title(repo: &str, members: usize) -> String {
    if members >= 2 {
        format!("Environment: {repo}")
    } else {
        "Environment".into()
    }
}

/// The approved bytes of each script in `paths`, as the approval check
/// read them; an error naming the first one that was missing.
fn approved_scripts(paths: &[PathBuf], bytes: &ScriptBytes) -> Result<Vec<Script>, String> {
    paths
        .iter()
        .map(|p| {
            let bytes = bytes
                .get(p)
                .ok_or_else(|| format!("{} is missing", p.display()))?;
            Ok(Script {
                file_name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "script".into()),
                bytes: bytes.clone(),
            })
        })
        .collect()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether nothing listens on `port` on 127.0.0.1 (a bind test).
pub(crate) fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn port_answers(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(200),
    )
    .is_ok()
}

/// Records whose Start tab session is gone (the tmux server was killed, or
/// the computer restarted): their saved tabs would come back as plain
/// shells titled Environment, so they are dropped from `panes` before any
/// pane restores. Closed records count too: an Ended one keeps its tab
/// until the next Start. `live` is `None` when tmux could not be asked.
pub(crate) fn prune_dead_start_tabs(
    panes: &mut crate::panes_state::PanesState,
    store: &EnvStore,
    live: Option<&[String]>,
) -> bool {
    let Some(live) = live else { return false };
    let mut changed = false;
    for rec in &store.records {
        let session = crate::tmux::session_name(&rec.pane_key, rec.tab_id);
        if live.contains(&session) {
            continue;
        }
        if let Some(wp) = panes.worktrees.get_mut(&rec.pane_key) {
            let before = wp.tabs.len();
            wp.tabs.retain(|t| t.id != rec.tab_id);
            changed |= wp.tabs.len() != before;
        }
    }
    changed
}

/// What one poll asks, read on the UI thread.
struct PollJob {
    data_dir: PathBuf,
    /// name, files, Start tab session, its tab id, port
    records: Vec<(String, EnvFiles, String, u64, u16)>,
    /// task id, attempt, setup's done file
    done_files: Vec<(String, u64, PathBuf)>,
    repos: Vec<(String, PathBuf)>,
    /// The selected task's member worktrees.
    members: Vec<PathBuf>,
}

/// What one poll saw of one open record's runner files.
struct Polled {
    name: String,
    /// The files are from the record's own launch (`EnvFiles::is_launch`);
    /// else they are the last launch's, while a Start (maybe in another
    /// instance) prepares the folder, and say nothing about this one.
    current: bool,
    pid_alive: bool,
    has_pid: bool,
    exit: Option<i32>,
    report: Report,
    port_answers: bool,
}

/// What one poll found, off the UI thread.
struct PollResult {
    sessions: Option<Vec<String>>,
    records: Vec<Polled>,
    /// task id, attempt, setup's exit status once written
    done: Vec<(String, u64, Option<i32>)>,
    has_start: Vec<(String, bool)>,
    has_compose: Vec<(PathBuf, bool)>,
    machine: Option<task_env::Machine>,
    settings: EnvSettings,
}

fn run_poll(job: PollJob) -> PollResult {
    let sessions = crate::tmux::try_live_sessions();
    let records = job
        .records
        .into_iter()
        .map(|(name, files, _session, tab_id, port)| {
            // Before the files: a launch writes it last. And again after
            // them: a Start (maybe the other instance's) that replaced them
            // meanwhile leaves a mix that is no launch's.
            let current = files.is_launch(tab_id);
            let pid = files.read_pid();
            let pid_alive = pid.is_some_and(task_env::pid_alive);
            let exit = files.read_exit();
            let report = task_env::parse(&files.read_report());
            let current = current && files.is_launch(tab_id);
            let answers =
                current && pid_alive && exit.is_none() && report.url.is_none() && port_answers(port);
            Polled {
                name,
                current,
                pid_alive,
                has_pid: pid.is_some(),
                exit,
                report,
                port_answers: answers,
            }
        })
        .collect();
    let done = job
        .done_files
        .into_iter()
        .map(|(task_id, attempt, path)| {
            // The runner writes a short plain file in the task's app-only
            // folder; anything else there is not its status.
            let code = os_compat::private_fs::read_regular_capped(&path, 64)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .and_then(|t| task_env::parse_setup_exit(&t));
            (task_id, attempt, code)
        })
        .collect();
    let has_start = job
        .repos
        .into_iter()
        .map(|(repo, root)| {
            let has = HooksConfig::load(&root, &job.data_dir, &repo)
                .is_ok_and(|c| !c.start.is_empty());
            (repo, has)
        })
        .collect();
    let has_compose = job
        .members
        .into_iter()
        .map(|path| {
            let has = task_env::compose_file(&path).is_some();
            (path, has)
        })
        .collect();
    PollResult {
        sessions,
        records,
        done,
        has_start,
        has_compose,
        machine: task_env::Machine::load(&job.data_dir).ok().flatten(),
        settings: EnvSettings::load(&job.data_dir),
    }
}

/// What a Start does off the UI thread, captured up front. It holds the
/// environment's gate until it is dropped, when the launch has ended.
struct LaunchJob {
    files: EnvFiles,
    /// The built-in backend's compose override, written into
    /// `HARNESS_ENV_DIR` before its start script runs.
    compose_override: Option<String>,
    env: Vec<(String, String)>,
    worktree: PathBuf,
    start: Vec<Script>,
    stop: Vec<Script>,
    port: u16,
    warn_busy: bool,
    /// The sessions of the launches this one replaces.
    old_sessions: Vec<String>,
    old_pid: Option<u32>,
    tab_id: u64,
    session: String,
    /// Where the record is, to roll it back to `previous` should nothing
    /// of this launch run.
    data_dir: PathBuf,
    name: String,
    /// The record before this Start (open or closed); `None` when it made
    /// the record.
    previous: Option<EnvRecord>,
    _hold: GateHold,
}

/// How a launch went.
#[derive(Debug)]
enum Launched {
    /// The runner's session is there; whether the port was busy.
    Started { busy: bool },
    /// It failed before the start script could run.
    NotRun(String),
    /// tmux failed or did not answer after it was asked to start the
    /// runner: the script may be running. The record stays open.
    Uncertain { error: String, session_alive: bool },
}

/// Ready the environment's folder and start its runner in a headless tmux
/// session. Blocking: run off-thread. Lets go of the gate as it returns.
///
/// The last launch's stop copy and report stay until this launch is
/// committed ([`EnvFiles::commit_launch`]): a launch that fails before
/// leaves the old backend its own cleanup. When nothing of it ran, its
/// record goes back to what it was before letting go of the gate too, so
/// a stop that runs next sees the launch before with its own files.
fn launch(job: LaunchJob) -> Launched {
    match launch_runner(&job) {
        Launched::NotRun(e) => match roll_back(&job) {
            Ok(()) => Launched::NotRun(e),
            Err(save) => Launched::NotRun(format!("{e} (and could not be saved: {save})")),
        },
        launched => launched,
    }
}

/// Nothing of `job`'s launch ran: its record, while still this launch's
/// and open, goes back to what it was, and one this Start made closes.
fn roll_back(job: &LaunchJob) -> Result<(), String> {
    let mut store = EnvStore::load_strict(&job.data_dir).map_err(|e| e.to_string())?;
    store
        .update(|s| {
            let Some(r) = s.get_mut(&job.name).filter(|r| r.open && r.tab_id == job.tab_id) else {
                return;
            };
            match &job.previous {
                Some(prev) => *r = prev.clone(),
                None => {
                    r.open = false;
                    r.outcome = Some(Outcome::Stopped);
                }
            }
        })
        .map_err(|e| e.to_string())
}

/// [`launch`] up to its result, the gate held throughout.
fn launch_runner(job: &LaunchJob) -> Launched {
    for old in &job.old_sessions {
        if let Err(e) = crate::tmux::kill_session_exact(old) {
            return Launched::NotRun(format!("the old Start tab did not end: {e}"));
        }
    }
    // The old runner must be gone before its files are replaced (sh reads a
    // script as it runs) and before a plain server binds the port again.
    if let Some(pid) = job.old_pid {
        let deadline = Instant::now() + Duration::from_secs(5);
        while task_env::pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let files = &job.files;
    let prepared = (|| -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        files.create().map_err(io)?;
        if let Some(yaml) = &job.compose_override {
            files
                .write_compose_override(yaml)
                .map_err(|e| format!("compose override: {e}"))?;
        }
        let start = task_env::copy_start_scripts(&job.start, files)
            .map_err(|e| format!("start copy: {e}"))?;
        task_env::write_runner(&job.env, &job.worktree, &start, files).map_err(io)?;
        let staged = task_env::stage_stop_script(&job.stop, files, job.tab_id)
            .map_err(|e| format!("stop copy: {e}"))?;
        files.commit_launch(job.tab_id, staged).map_err(io)
    })();
    if let Err(e) = prepared {
        return Launched::NotRun(e);
    }
    let busy = job.warn_busy && !port_free(job.port);

    let runner = files.runner().to_string_lossy().into_owned();
    let (program, args) =
        worktrees::interactive_login_command(&format!("sh {}", crate::tmux::shell_quote(&runner)));
    let log = format!(
        "cat >> {}",
        crate::tmux::shell_quote(&files.start_log().to_string_lossy())
    );
    let worktree = job.worktree.to_string_lossy().into_owned();
    // Its one window, exactly: a bare name also matches longer ones.
    let window = format!("{}:", crate::tmux::exact_target(&job.session));
    let mut argv: Vec<String> = vec![
        "new-session".into(),
        "-d".into(),
        "-s".into(),
        job.session.clone(),
        "-c".into(),
        worktree,
        program,
    ];
    argv.extend(args);
    // One invocation: the server runs these before it handles the runner's
    // exit, so even a start that fails at once keeps its output.
    argv.extend(
        [
            ";", "set-option", "-w", "-t", &window, "remain-on-exit", "on", ";",
            "pipe-pane", "-t", &window, "-o", &log,
        ]
        .map(String::from),
    );
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let out = crate::tmux::run_bounded(&argv, Duration::from_secs(5));
    if out.as_ref().is_some_and(|o| o.status.success()) {
        files.finish_launch(job.tab_id);
        return Launched::Started { busy };
    }
    let error = match &out {
        Some(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
        None => "tmux did not answer".into(),
    };
    // new-session may have started the runner before a later step failed.
    // Only a clear tmux error with no session and no sign of the runner
    // means nothing ran.
    let alive = crate::tmux::session_exists(&job.session);
    let ran = files.read_pid().is_some() || files.read_exit().is_some();
    if out.is_some() && alive == Some(false) && !ran {
        // Nothing ran: the last launch's stop copy and report come back
        // with its record, for the backend it may have made.
        if let Err(e) = files.undo_launch(job.tab_id) {
            return Launched::NotRun(format!("{error} (and its last stop copy could not be put back: {e})"));
        }
        Launched::NotRun(error)
    } else {
        files.finish_launch(job.tab_id);
        Launched::Uncertain {
            error,
            session_alive: alive != Some(false),
        }
    }
}

/// What [`HarnessWorkspace::env_launch`] starts.
pub(crate) struct EnvLaunch {
    pub task: worktrees::Task,
    pub member: worktrees::TaskMember,
    pub repo_root: PathBuf,
    pub start: Vec<Script>,
    pub stop: Vec<Script>,
    /// Added to the record's `env` (the built-in backend's `OO_REMOTE_*`).
    pub extra_env: Vec<(String, String)>,
    /// The built-in backend's compose override.
    pub compose_override: Option<String>,
    /// The name the consent dialog showed, which the Start must use.
    pub expect_name: Option<String>,
    pub redeploy: bool,
    pub auto: bool,
}

impl HarnessWorkspace {
    /// Whether this build can run environments here: tmux is there, and
    /// never on Windows (out of milestone 1, whatever tmux it has).
    pub(crate) fn envs_supported(&self) -> bool {
        #[cfg(windows)]
        {
            let _ = self;
            false
        }
        #[cfg(not(windows))]
        {
            self.has_tmux
        }
    }

    /// The task's environments' worst mark, for its sidebar dot.
    pub(crate) fn env_task_mark(&self, task_id: &str) -> Option<Mark> {
        task_env::worst(
            self.envs
                .store
                .records
                .iter()
                .filter(|r| r.task_id == task_id)
                .map(|r| self.envs.state(r)),
        )
    }

    /// Whether `task_id` is gone for environments: removed, or archived
    /// (its rows are no longer on screen).
    pub(crate) fn env_task_gone(&self, task_id: &str) -> bool {
        self.task_store.get(task_id).is_none_or(|t| t.archived)
    }

    /// Open records whose task is gone: the Left running list.
    pub(crate) fn env_left_from_removed(&self) -> Vec<EnvRecord> {
        self.envs
            .store
            .records
            .iter()
            .filter(|r| r.open && self.env_task_gone(&r.task_id))
            .cloned()
            .collect()
    }

    /// The selected task, for the Environment tool tab.
    pub(crate) fn env_selected_task(&self) -> Option<String> {
        match &self.selection {
            Selection::Task { task_id, .. } => Some(task_id.clone()),
            Selection::Worktree(id) => self.manager.registry.get(id).and_then(|e| e.task_id.clone()),
            Selection::Main(_) => None,
        }
        .filter(|t| !self.env_task_gone(t))
    }

    /// The rail badge: `(count, color)` and the tooltip.
    pub(crate) fn env_badge(&self) -> (usize, Option<Mark>, String) {
        let task = self.env_selected_task();
        let open: Vec<EnvState> = task
            .as_deref()
            .map(|t| {
                self.envs
                    .store
                    .open_for_task(t)
                    .map(|r| self.envs.state(r))
                    .collect()
            })
            .unwrap_or_default();
        let left = self.env_left_from_removed().len();
        let count = |state: EnvState| open.iter().filter(|s| **s == state).count();
        let mut mark = task_env::worst(open.iter().copied());
        if left > 0 {
            mark = Some(Mark::Red);
        }
        let tip = rail_tip(
            count(EnvState::Running),
            count(EnvState::Disconnected),
            count(EnvState::Failed),
            left + count(EnvState::LeftRunning),
        );
        (open.len() + left, mark, tip)
    }

    /// The members of `task` whose project's switch is on and that have a
    /// start script: what starts with the task. The switches are read from
    /// disk, as another instance may have changed them.
    pub(crate) fn env_autostart_members(&mut self, task: &worktrees::Task) -> Vec<String> {
        self.envs.settings = EnvSettings::load(&self.data_dir);
        task.members
            .iter()
            .filter(|m| self.envs.settings.start_with_task(&m.repo))
            .filter(|m| {
                self.manager
                    .registry
                    .get(&m.worktree_id)
                    .and_then(|e| HooksConfig::load(&e.repo_root, &self.data_dir, &m.repo).ok())
                    .is_some_and(|c| !c.start.is_empty())
            })
            .map(|m| m.repo.clone())
            .collect()
    }

    /// The Start prompt was approved: start each of `repos`. An auto-start
    /// whose Start with the task switch was turned off while the prompt
    /// was open (here or in another instance) starts nothing; a Start or
    /// Redeploy pressed by hand does not depend on the switch.
    pub(crate) fn env_start_approved(
        &mut self,
        task_id: &str,
        repos: Vec<String>,
        redeploy: bool,
        auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if auto {
            self.envs.settings = EnvSettings::load(&self.data_dir);
        }
        for repo in repos {
            if auto && !self.envs.settings.start_with_task(&repo) {
                continue;
            }
            self.env_start(task_id, &repo, redeploy, auto, window, cx);
        }
    }

    /// Apply the auto-start rule for `task_id`'s `repos`.
    pub(crate) fn env_autostart(
        &mut self,
        task_id: &str,
        repos: Vec<String>,
        setup: task_env::SetupOutcome,
        done_file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.envs.pending.retain(|p| p.task_id != task_id);
        if repos.is_empty() {
            return;
        }
        match task_env::autostart_decision(setup, self.envs_supported()) {
            task_env::AutoStart::StartNow => {
                // A switch turned off (here or in another instance) while
                // setup ran starts nothing.
                self.envs.settings = EnvSettings::load(&self.data_dir);
                for repo in repos {
                    // One started on demand while setup ran is not started
                    // again: that would be a Redeploy nobody asked for.
                    // The store's own check, in the Start's transaction, also
                    // sees one the other instance started since this read.
                    let open = self.envs.store.find(task_id, &repo).is_some_and(|r| r.open);
                    if self.envs.settings.start_with_task(&repo) && !open {
                        self.env_start(task_id, &repo, false, true, window, cx);
                    }
                }
            }
            task_env::AutoStart::Wait => {
                if let Some(done_file) = done_file {
                    self.envs.attempts += 1;
                    self.envs.pending.push(PendingAutoStart {
                        task_id: task_id.to_string(),
                        attempt: self.envs.attempts,
                        repos,
                        done_file,
                    });
                }
            }
            task_env::AutoStart::Skip(Some(note)) => {
                self.set_error_note(note.to_string());
                cx.notify();
            }
            task_env::AutoStart::Skip(None) => {}
        }
    }

    /// Drop `task_id`'s pending auto-start (setup could not be typed, the
    /// task is ending).
    pub(crate) fn env_drop_pending(&mut self, task_id: &str) {
        self.envs.pending.retain(|p| p.task_id != task_id);
    }

    /// Start (or, with `redeploy`, restart without stop) `repo`'s
    /// environment on `task_id`. An `auto` start (by the Start with the
    /// task switch) starts nothing over an open record: that would be a
    /// Redeploy nobody asked for.
    pub(crate) fn env_start(
        &mut self,
        task_id: &str,
        repo: &str,
        redeploy: bool,
        auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.envs_supported() {
            self.set_error_note(task_env::autostart::NEEDS_TMUX.into());
            cx.notify();
            return;
        }
        // Started now, it does not start again when setup ends.
        if !redeploy {
            consume_pending(&mut self.envs.pending, task_id, repo);
        }
        // A task being archived or removed starts nothing new.
        if self.ending.contains_key(task_id) {
            return;
        }
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        let Some(member) = task.members.iter().find(|m| m.repo == repo).cloned() else {
            return;
        };
        let Some(repo_root) = self
            .manager
            .registry
            .get(&member.worktree_id)
            .map(|e| e.repo_root.clone())
        else {
            return;
        };
        // The built-in backend (M5) is chosen before the project's scripts
        // are read: it asks, or continues an approved run, on its own.
        if self.env_start_builtin_route(&task, &member, &repo_root, redeploy, auto, window, cx) {
            return;
        }
        let (cfg, bytes) = match HooksConfig::load_trusted_bytes(&repo_root, &self.data_dir, repo) {
            Ok(loaded) => loaded,
            Err(HooksError::Untrusted {
                repo_root,
                review,
                key,
                print,
                ..
            }) => {
                let approval = HookApproval {
                    name: repo.to_string(),
                    root: repo_root,
                    review: *review,
                    allow_unshown: false,
                    key,
                    print,
                };
                ask_to_start(
                    &mut self.hook_trust,
                    &mut self.hook_trust_waiting,
                    approval,
                    task_id,
                    repo,
                    redeploy,
                    auto,
                );
                self.set_note("start is waiting for you to approve the project's scripts".into());
                cx.notify();
                return;
            }
            Err(e) => {
                self.set_error_note(format!("environment {repo}: {e}"));
                cx.notify();
                return;
            }
        };
        if cfg.start.is_empty() {
            self.set_error_note(format!("{repo} has no start script"));
            cx.notify();
            return;
        }
        // Only the bytes the approval check read run, never the files again.
        let scripts = approved_scripts(&cfg.start, &bytes)
            .and_then(|start| approved_scripts(&cfg.stop, &bytes).map(|stop| (start, stop)));
        let (start, stop) = match scripts {
            Ok(s) => s,
            Err(e) => {
                self.set_error_note(format!("environment {repo}: {e}"));
                cx.notify();
                return;
            }
        };
        self.env_launch(
            EnvLaunch {
                task,
                member,
                repo_root,
                start,
                stop,
                extra_env: Vec::new(),
                compose_override: None,
                expect_name: None,
                redeploy,
                auto,
            },
            window,
            cx,
        );
    }

    /// Save the record and launch the Start tab of `l`'s environment: the
    /// part of a Start that a project's own scripts and the built-in
    /// backend share, once the scripts to run are known (approved, or the
    /// shipped pair after the user said Send and start).
    pub(crate) fn env_launch(&mut self, l: EnvLaunch, window: &mut Window, cx: &mut Context<Self>) {
        let EnvLaunch {
            task,
            member,
            repo_root,
            start,
            stop,
            extra_env,
            compose_override,
            expect_name,
            redeploy,
            auto,
        } = l;
        let task_id = task.id.as_str();
        let repo = member.repo.as_str();
        if let Some(rec) = self.envs.store.find(task_id, repo)
            && (self.envs.busy(&rec.name) || self.envs.launching.contains_key(&rec.name))
        {
            return;
        }
        let hook_env = HookEnv {
            repo_root,
            worktree: member.path.clone(),
            branch: member.branch.clone(),
            task_slug: task.slug.clone(),
            task_id: Some(task_id.to_string()),
            home_worktree: task.home_path().map(Path::to_path_buf),
        };
        let pane_key = a2a_broker::task_member_pane_key(task_id, &member.worktree_id);
        let tab_id = self.next_tab_id();
        let session = crate::tmux::session_name(&pane_key, tab_id);
        let data_dir = self.data_dir.clone();
        let has_stop_copy = !stop.is_empty();

        // The name, its port and the open record are one transaction, so
        // another instance can neither take the same port nor lose the
        // record. The environment's gate is taken in it, before the launch
        // is published: a stop (here or in the other instance) waits for
        // this Start. Nothing runs unless it was saved.
        let gates = &mut self.envs.gates;
        let saved = self.envs.store.update(|s| {
            // Its task is being archived or removed (maybe in the other
            // instance), which stops only what it saw open.
            if s.is_ending(task_id) {
                return Err(format!("environment {repo}: its task is being archived or removed"));
            }
            let previous = s.find(task_id, repo).cloned();
            // Open as the file is now (maybe by the other instance): an
            // auto-start leaves it be.
            if auto_start_refused(auto, previous.as_ref()) {
                return Err(String::new());
            }
            let name = match &previous {
                Some(rec) => rec.name.clone(),
                None => task_env::env_name(&task.slug, repo, &s.names()),
            };
            // The consent dialog named the folder on the machine after this
            // name: a Start that would use another sends nothing.
            if expect_name.as_ref().is_some_and(|n| *n != name) {
                return Err(format!(
                    "environment {repo} did not start: it changed while you were asked. Start it again"
                ));
            }
            let hold = gate_of(gates, &data_dir, &name)
                .try_hold()
                .ok_or_else(|| format!("environment {name} is being started or stopped"))?;
            let port = task_env::reserve(&mut s.ports, &name, port_free)
                .ok_or_else(|| format!("environment {name}: no free port left"))?;
            let files = EnvFiles::new(&data_dir, &name);
            let mut env: Vec<(String, String)> = hook_env.to_map().into_iter().collect();
            env.extend(task_env::env_vars(&name, port, &files));
            env.extend(extra_env.iter().cloned());
            env.sort();
            let rec = EnvRecord {
                name: name.clone(),
                task_id: task_id.to_string(),
                task_slug: task.slug.clone(),
                task_name: task.name.clone(),
                repo: repo.to_string(),
                worktree: member.path.clone(),
                pane_key: pane_key.clone(),
                tab_id,
                // The launches this one replaces, until it has ended them.
                retiring: previous
                    .as_ref()
                    .filter(|r| r.tab_id != 0)
                    .map(record_sessions)
                    .unwrap_or_default(),
                port,
                opened_at: previous
                    .as_ref()
                    .filter(|r| r.open)
                    .map_or_else(now_secs, |r| r.opened_at),
                open: true,
                outcome: None,
                has_stop_copy,
                // As the report file: only the id carries over.
                last_report: Report {
                    id: previous.as_ref().and_then(|r| r.last_report.id.clone()),
                    ..Report::default()
                },
                last_stop_error: None,
                env,
                updated: 0,
            };
            s.upsert(rec.clone());
            Ok::<_, String>((rec, previous, hold))
        });
        // `previous` is what the record was before this Start (open or
        // closed), to put back if nothing of this Start runs.
        let (rec, previous, hold) = match saved {
            Ok(Ok(saved)) => saved,
            // An auto-start of an environment already open: nothing to say.
            Ok(Err(e)) if e.is_empty() => {
                cx.notify();
                return;
            }
            Ok(Err(e)) => {
                self.set_error_note(e);
                cx.notify();
                return;
            }
            Err(e) => {
                self.set_error_note(format!("environment {repo} did not start: could not save it: {e}"));
                cx.notify();
                return;
            }
        };
        let name = rec.name.clone();
        let files = EnvFiles::new(&self.data_dir, &name);

        // The old Start tab closes; its session (and any an interrupted
        // Redeploy left) ends off-thread.
        if let Some(prev) = previous.as_ref().filter(|r| r.tab_id != 0) {
            self.env_remove_tab(&prev.pane_key, prev.tab_id, cx);
        }
        let old_sessions = rec.retiring.clone();
        let old_pid = files.read_pid();
        self.envs.launching.insert(name.clone(), Instant::now());
        self.envs.grace_spent.remove(&name);
        self.envs.live.remove(&name);
        self.envs.notes.remove(&name);
        self.envs.output.remove(&name);
        let job = LaunchJob {
            files,
            compose_override,
            env: rec.env.clone(),
            worktree: member.path.clone(),
            start,
            stop,
            port: rec.port,
            warn_busy: !redeploy,
            old_sessions,
            old_pid,
            tab_id,
            session: session.clone(),
            data_dir: self.data_dir.clone(),
            name: name.clone(),
            previous,
            _hold: hold,
        };
        let port = rec.port;
        let title = start_tab_title(repo, task.members.len());
        let worktree = member.path.clone();
        self.set_note(format!(
            "{} environment {name}…",
            if redeploy { "redeploying" } else { "starting" }
        ));
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let launched = cx.background_spawn(async move { launch(job) }).await;
            let _ = view.update_in(cx, |ws, window, cx| {
                if ws.env_launched(&name, tab_id, launched, port) {
                    ws.env_attach_tab(&pane_key, tab_id, &session, &title, &worktree, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A launch ended: keep, roll back or close the record it opened, and
    /// say how it went. Returns whether to attach its tab: only while this
    /// Start is still the record's, no stop is ending it (a Stop or an
    /// archive pressed meanwhile) and its session is there.
    fn env_launched(
        &mut self,
        name: &str,
        tab_id: u64,
        launched: Launched,
        port: u16,
    ) -> bool {
        let mut this_start = self
            .envs
            .store
            .get(name)
            .is_some_and(|r| r.open && r.tab_id == tab_id);
        let stopping = self.envs.stops.contains_key(name);
        // Past NotRun, the launches it replaced were confirmed ended: they
        // are retired only now. The same transaction says whether the
        // record is still this launch's as the file has it, which the
        // cache may not know yet (the other instance's Start or stop).
        if !matches!(launched, Launched::NotRun(_)) {
            let retired = self.envs.store.update(|s| match s.get_mut(name).filter(|r| r.tab_id == tab_id) {
                Some(r) => {
                    r.retiring.clear();
                    r.open
                }
                None => false,
            });
            match retired {
                Ok(fresh) => this_start = fresh,
                Err(e) => log::warn!("environment {name}: could not save its launch: {e}"),
            }
        }
        match launched {
            Launched::NotRun(e) => {
                // Nothing of this Start ran, and the launch put its record
                // back under the gate ([`launch`]): show it as it is now.
                self.envs.launching.remove(name);
                self.envs.store.reload();
                self.set_error_note(format!("environment {name} did not start: {e}"));
                false
            }
            _ if !this_start || stopping => {
                // A stop (or a later Start) has it now.
                self.envs.launching.remove(name);
                false
            }
            Launched::Started { busy } => {
                if busy {
                    self.envs
                        .notes
                        .insert(name.to_string(), format!("port {port} is in use by another program"));
                }
                // The grace for its pid starts now that the runner exists.
                self.envs.launching.insert(name.to_string(), Instant::now());
                self.set_note(format!("started environment {name}"));
                true
            }
            Launched::Uncertain {
                error,
                session_alive,
            } => {
                // It may be running: the record stays open, so Stop and
                // archive still run its stop copy.
                if session_alive {
                    self.envs.launching.insert(name.to_string(), Instant::now());
                } else {
                    self.envs.launching.remove(name);
                }
                self.set_error_note(format!(
                    "environment {name} may have started ({error}); stop it to be sure"
                ));
                session_alive
            }
        }
    }

    /// Attach the Start tab for the session just made: into the pane when it
    /// is live, else into its saved tabs, restored (and attached) when the
    /// pane opens.
    #[allow(clippy::too_many_arguments)]
    fn env_attach_tab(
        &mut self,
        pane_key: &str,
        tab_id: u64,
        session: &str,
        title: &str,
        worktree: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panes.contains_key(pane_key) {
            let session = crate::terminal_pane::TerminalSession {
                name: session.to_string(),
                attach_only: true,
                env: Vec::new(),
            };
            let path = worktree.to_path_buf();
            let content = TabContent::Terminal(
                cx.new(|cx| TerminalPane::new(path, None, Some(session), window, cx)),
            );
            self.attach_tab_inactive(
                pane_key,
                Tab {
                    id: tab_id,
                    title: title.to_string(),
                    content,
                    agent: None,
                },
            );
            self.save_panes(cx);
        } else {
            // A pane never opened gets its shell too: a restore that finds
            // only this tab would open no shell of its own.
            let shell = self
                .panes_state
                .worktrees
                .get(pane_key)
                .is_none_or(|w| w.tabs.is_empty())
                .then(|| self.next_tab_id());
            let wp = self
                .panes_state
                .worktrees
                .entry(pane_key.to_string())
                .or_default();
            if let Some(id) = shell {
                wp.tabs.push(crate::panes_state::TabRecord {
                    id,
                    kind: crate::panes_state::TabRecordKind::Shell,
                    title: "\u{276f}_ shell".to_string(),
                });
                wp.active = Some(id);
            }
            wp.tabs.push(crate::panes_state::TabRecord {
                id: tab_id,
                kind: crate::panes_state::TabRecordKind::Shell,
                title: title.to_string(),
            });
            crate::panes_state::save(&self.panes_path, &mut self.panes_state);
        }
    }

    /// The ids of pane `pane_key`'s tabs (live, else saved).
    fn env_tab_ids(&self, pane_key: &str) -> Vec<u64> {
        match self.panes.get(pane_key) {
            Some(pane) => pane.tabs.iter().map(|t| t.id).collect(),
            None => self
                .panes_state
                .worktrees
                .get(pane_key)
                .map(|wp| wp.tabs.iter().map(|t| t.id).collect())
                .unwrap_or_default(),
        }
    }

    /// Take tab `tab_id` out of pane `pane_key` (live or saved) without
    /// touching its session.
    fn env_remove_tab(&mut self, pane_key: &str, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get_mut(pane_key) {
            if let Some(ix) = pane.tabs.iter().position(|t| t.id == tab_id) {
                pane.remove_tab_at(ix);
                self.save_panes(cx);
            }
        } else if let Some(wp) = self.panes_state.worktrees.get_mut(pane_key)
            && wp.tabs.iter().any(|t| t.id == tab_id)
        {
            wp.tabs.retain(|t| t.id != tab_id);
            crate::panes_state::save(&self.panes_path, &mut self.panes_state);
        }
    }

    /// Redeploy `name`: end its start script and run start again, without
    /// stop, keeping the record and its id.
    pub(crate) fn env_redeploy(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.envs.store.get(name).cloned() else {
            return;
        };
        self.env_start(&rec.task_id, &rec.repo, true, false, window, cx);
    }

    /// Stop `name` (Retry too): run its stop copy off-thread, then end its
    /// Start tab; close the record on success, else leave it running. A
    /// Start still setting up its session is waited for.
    pub(crate) fn env_stop(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(job) = self.env_stop_job(name, false) else {
            return;
        };
        self.envs.launching.remove(name);
        self.envs.output.remove(name);
        self.set_note(format!("stopping environment {name}…"));
        cx.notify();
        cx.spawn(async move |view, cx| {
            let key = job.key.clone();
            let (launch, result) = cx
                .background_spawn(async move {
                    let result = job.run();
                    (job.launch(), result)
                })
                .await;
            let _ = view.update(cx, |ws, cx| {
                ws.env_stop_done(&key, launch, result, true, cx);
            });
        })
        .detach();
    }

    /// A new stop of `name`'s current launch (see [`EnvStopJob::new`]),
    /// recorded as in flight, when its record is open and no stop of it is
    /// in flight.
    fn env_stop_job(&mut self, name: &str, any_launch: bool) -> Option<EnvStopJob> {
        if self.envs.stops.contains_key(name) {
            return None;
        }
        let rec = self.envs.store.get(name).filter(|r| r.open)?.clone();
        let gate = self.envs.gate(name);
        let job = EnvStopJob::new(&self.data_dir, &rec, gate, any_launch);
        self.envs.stops.insert(name.to_string(), job.clone());
        Some(job)
    }

    /// A stop finished: close the record, or leave it running with the
    /// error. `note` says so in the toast (archive and remove fold it into
    /// their own note). A Stop and the archive after it share one result,
    /// so the second call finds the record closed and changes nothing. A
    /// stop of a launch the record has since moved past changes nothing
    /// either: not the newer launch's tab, state or record. `launch` is the
    /// one the stop acted on ([`EnvStopJob::launch`]), which for an
    /// archive's stop may not be `key`'s; `key` only clears the stop in
    /// flight. Returns the error when the record could not be saved.
    pub(crate) fn env_stop_done(
        &mut self,
        key: &StopKey,
        launch: u64,
        result: StopResult,
        note: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let name = key.name.as_str();
        if self.envs.stops.get(name).is_some_and(|j| j.key == *key) {
            self.envs.stops.remove(name);
        }
        // The stop found its launch closed or replaced: nothing of it changes.
        if matches!(result, Ok(false)) {
            cx.notify();
            return None;
        }
        let ok = result.is_ok();
        // A stop that succeeded closed the record itself, which a poll may
        // have seen already.
        let Some(rec) = self
            .envs
            .store
            .get(name)
            .cloned()
            .filter(|r| r.tab_id == launch && (r.open || ok))
        else {
            cx.notify();
            return None;
        };
        self.envs.launching.remove(name);
        // A stop that succeeded ended its session: only the tab is left. A
        // failed one may never have reached it (the gate or the record
        // could not be had), so the tab stays until the poll sees the
        // session gone.
        if ok {
            self.env_remove_tab(&key.pane_key, launch, cx);
            if let Some(live) = self.envs.live.get_mut(name) {
                live.runner_alive = false;
            }
        }
        let report = self.envs.report(&rec).clone();
        // Whether the record on disk is still this launch's: open, or (after
        // a stop that succeeded) closed by it. The stop closes it as it
        // ends; this closes it too should that save have failed.
        let saved = self.envs.store.update(|s| {
            let Some(r) = s
                .get_mut(name)
                .filter(|r| r.tab_id == launch && (r.open || ok))
            else {
                return false;
            };
            r.last_report = report;
            match result {
                Ok(_) => close_stopped(r),
                Err(e) => r.last_stop_error = Some(e),
            }
            true
        });
        let mut unsaved = None;
        if let Err(e) = saved {
            let e = format!("environment {name}: could not save its stop: {e}");
            self.set_error_note(e.clone());
            unsaved = Some(e);
        } else if matches!(saved, Ok(false)) {
            // Another launch's now: nothing of it changes.
        } else if ok {
            self.envs.live.remove(name);
            if note {
                self.set_note(format!("stopped environment {name}"));
            }
        } else if note {
            self.set_error_note(format!("environment {name} left running"));
        }
        self.env_forget_closed();
        cx.notify();
        unsaved
    }

    /// A task's archive or removal ended: other Starts of its environments
    /// may be published again, and its closed records go now if it was
    /// removed, not at the next poll.
    pub(crate) fn env_task_ended(&mut self, task_id: &str) {
        self.envs.unclear_ending.retain(|t| t != task_id);
        self.envs.unclear_ending.push(task_id.to_string());
        self.env_clear_ending();
        self.env_forget_closed();
    }

    /// Clear this instance's ending marks of the tasks whose end is over.
    /// One that cannot be saved now is tried again at the next tick, so a
    /// restored task can start its environments once the store recovers.
    /// Only this instance's mark goes, never another's.
    fn env_clear_ending(&mut self) {
        if self.envs.unclear_ending.is_empty() {
            return;
        }
        let tasks = self.envs.unclear_ending.clone();
        let cleared = self.envs.store.update(|s| {
            for task in &tasks {
                s.clear_ending(task);
            }
        });
        match cleared {
            Ok(()) => self.envs.unclear_ending.clear(),
            Err(e) => log::warn!("could not clear the end of {}: {e}", tasks.join(", ")),
        }
    }

    /// Closed records whose task was removed go, with their folder and port.
    fn env_forget_closed(&mut self) {
        let candidates: Vec<(String, String)> = self
            .envs
            .store
            .records
            .iter()
            .filter(|r| !r.open && self.task_store.get(&r.task_id).is_none())
            .map(|r| (r.name.clone(), r.task_id.clone()))
            .collect();
        if candidates.is_empty() {
            return;
        }
        // This window's tasks may be older than the other instance's: a
        // task counts as removed only when tasks.json no longer has it.
        let tasks = match worktrees::TaskStore::load(self.data_dir.join("tasks.json")) {
            Ok(tasks) => tasks,
            Err(e) => {
                log::warn!("environments: tasks could not be read ({e}); nothing forgotten");
                return;
            }
        };
        let gone = forgettable(candidates, |task| tasks.get(task).is_some());
        if gone.is_empty() {
            return;
        }
        let data_dir = self.data_dir.clone();
        let removed = self.envs.store.update(|s| forget_in(s, &data_dir, &gone));
        let names = match removed {
            Ok(names) => names,
            Err(e) => {
                log::warn!("could not save environments: {e}");
                return;
            }
        };
        for name in names {
            self.envs.live.remove(&name);
            self.envs.gates.remove(&name);
            self.envs.grace_spent.remove(&name);
        }
    }

    /// Dismiss a Left running entry without running anything (after its
    /// confirmation, shown for launch `tab_id`). A newer launch that
    /// replaced it since (maybe the other instance's) is left open.
    pub(crate) fn env_dismiss(&mut self, name: &str, tab_id: u64, cx: &mut Context<Self>) {
        self.envs.confirm_dismiss = None;
        if self.envs.busy(name) {
            return;
        }
        let saved = self.envs.store.update(|s| {
            let Some(r) = s.get_mut(name).filter(|r| r.open && r.tab_id == tab_id) else {
                return false;
            };
            r.open = false;
            r.outcome = Some(Outcome::Stopped);
            r.last_stop_error = None;
            true
        });
        match saved {
            Ok(false) => {
                self.set_note(format!("environment {name} was started again; not dismissed"));
            }
            Ok(true) => {
                self.env_forget_closed();
                self.set_note(format!("dismissed environment {name}"));
            }
            Err(e) => self.set_error_note(format!("environment {name}: could not save it: {e}")),
        }
        cx.notify();
    }

    /// Show output: the Start tab when it is live, else the log's tail in
    /// the row (toggled), read off the UI thread.
    pub(crate) fn env_show_output(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.envs.store.get(name).cloned() else {
            return;
        };
        let live_tab = self.envs.live.get(name).is_some_and(|l| l.runner_alive)
            && !self.env_task_gone(&rec.task_id);
        if live_tab && let Some(member) = a2a_broker::parse_task_member_pane_key(&rec.pane_key).map(|(_, w)| w.to_string()) {
            self.select(
                Selection::Task {
                    task_id: rec.task_id.clone(),
                    member_id: Some(member),
                },
                window,
                cx,
            );
            if let Some(pane) = self.panes.get_mut(&rec.pane_key)
                && pane.tabs.iter().any(|t| t.id == rec.tab_id)
            {
                pane.active = rec.tab_id;
                self.focus_active_pane(window, cx);
                self.save_panes(cx);
                cx.notify();
                return;
            }
        }
        if self.envs.output.remove(name).is_some() {
            cx.notify();
            return;
        }
        let files = EnvFiles::new(&self.data_dir, name);
        // A failed stop's output while it is left running; else the
        // start's (a server may still write to it as it shuts down).
        let log = if rec.open && rec.last_stop_error.is_some() {
            files.stop_log()
        } else {
            files.start_log()
        };
        let name = name.to_string();
        cx.spawn(async move |view, cx| {
            let text = cx
                .background_spawn(async move { task_env::tail_lines(&log, OUTPUT_LINES) })
                .await;
            let _ = view.update(cx, |ws, cx| {
                ws.envs.output.insert(
                    name,
                    if text.trim().is_empty() { "(no output)".into() } else { text },
                );
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn env_open(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(url) = openable_env_link(url) {
            cx.open_url(url);
        }
    }

    pub(crate) fn env_copy(&mut self, url: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.to_string()));
        self.set_note("link copied".into());
        cx.notify();
    }

    /// Toggle project `repo`'s Start with the task switch. Not part of the
    /// hooks file, so it asks for no approval. Set in the settings on disk,
    /// so another instance's switches are kept.
    pub(crate) fn env_toggle_start_with_task(&mut self, repo: &str, cx: &mut Context<Self>) {
        let on = !self.envs.settings.start_with_task(repo);
        self.envs.settings_gen += 1;
        match EnvSettings::set_saved(&self.data_dir, repo, on) {
            Ok(fresh) => self.envs.settings = fresh,
            Err(e) => self.set_error_note(format!("could not save the switch: {e}")),
        }
        cx.notify();
    }

    /// The task is being archived or removed: what to stop first, marked
    /// Stopping. A stop of the same launch already in flight is shared, so
    /// the end waits for it, then stops the launch open should that stop
    /// have found its own gone ([`EnvStopJob::for_end`]). Each Start tab is taken out of its pane now,
    /// so the pane teardown leaves its session for the stop, which ends it
    /// after the stop script ran. Its pending auto-start goes. Removing an
    /// archived task reads its records too: one whose stop failed when it
    /// was archived is still open, and gets another stop.
    ///
    /// The records are read from the file as it is now, in the transaction
    /// that marks the task ending: a Start the other instance published
    /// before is in it, and none can be published after until the end is
    /// over ([`Self::env_task_ended`]). An error when the file cannot be
    /// read: nothing may be torn down then, or an environment it holds
    /// would never be stopped.
    pub(crate) fn env_jobs_for_end(
        &mut self,
        task_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Vec<EnvStopJob>, String> {
        let recs = end_snapshot(&mut self.envs.store, task_id).map_err(|e| e.to_string())?;
        // A new end of the task: an earlier one's clear must not undo its mark.
        self.envs.unclear_ending.retain(|t| t != task_id);
        self.env_drop_pending(task_id);
        let mut jobs = Vec::new();
        for rec in recs {
            let job = match self.envs.stops.get(&rec.name) {
                Some(job) if job.key.tab_id == rec.tab_id => job.for_end(),
                // In flight for an older launch: this one waits for it.
                Some(_) => EnvStopJob::new(&self.data_dir, &rec, self.envs.gate(&rec.name), true),
                None => match self.env_stop_job(&rec.name, true) {
                    Some(job) => job,
                    None => continue,
                },
            };
            self.envs.launching.remove(&rec.name);
            // Every Start tab it may still have, a launch's it replaced but
            // never saw end too: the pane teardown must leave their
            // sessions to the stop.
            let sessions = record_sessions(&rec);
            for id in self.env_tab_ids(&rec.pane_key) {
                if sessions.contains(&crate::tmux::session_name(&rec.pane_key, id)) {
                    self.env_remove_tab(&rec.pane_key, id, cx);
                }
            }
            jobs.push(job);
        }
        Ok(jobs)
    }

    /// Whether the poll has anything to watch.
    fn env_poll_wanted(&self) -> bool {
        !self.envs.pending.is_empty() || self.envs.store.records.iter().any(|r| r.open)
    }

    /// One tick of the environments loop (every 500 ms): poll when files
    /// changed, every [`POLL_EVERY`] while anything is open or waiting,
    /// every [`IDLE_POLL_EVERY`] otherwise, and once at launch.
    pub(crate) fn env_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Events that arrive while a poll runs wait in the watcher for the
        // next tick: draining them now would lose them.
        if self.envs.polling {
            return;
        }
        self.env_clear_ending();
        let changed = self.envs.watcher.as_ref().is_some_and(|w| w.changed());
        let due = self.envs.last_poll.is_none_or(|t| t.elapsed() >= POLL_EVERY);
        let idle_due = self.envs.last_poll.is_none_or(|t| t.elapsed() >= IDLE_POLL_EVERY);
        if !(changed
            || idle_due
            || (due && (self.env_poll_wanted() || self.prefs.tool_tab == ToolTab::Environment)))
        {
            return;
        }
        self.envs.polling = true;
        self.envs.last_poll = Some(Instant::now());
        // Another instance's starts and stops.
        self.envs.store.reload();
        if self.envs.store.error != self.envs.store_error {
            self.envs.store_error = self.envs.store.error.clone();
            if let Some(e) = &self.envs.store_error {
                self.set_error_note(format!("environments could not be read: {e}"));
                cx.notify();
            }
        }
        // A record whose Start is still setting up its session is left out:
        // its files are about to be replaced, so they say nothing yet.
        let job = PollJob {
            data_dir: self.data_dir.clone(),
            records: self
                .envs
                .store
                .records
                .iter()
                .filter(|r| r.open && !self.envs.gates.get(&r.name).is_some_and(Gate::is_held))
                .map(|r| {
                    (
                        r.name.clone(),
                        EnvFiles::new(&self.data_dir, &r.name),
                        crate::tmux::session_name(&r.pane_key, r.tab_id),
                        r.tab_id,
                        r.port,
                    )
                })
                .collect(),
            done_files: self
                .envs
                .pending
                .iter()
                .map(|p| (p.task_id.clone(), p.attempt, p.done_file.clone()))
                .collect(),
            repos: self
                .data
                .repos
                .iter()
                .map(|r| (r.name.clone(), r.repo_root.clone()))
                .collect(),
            members: self
                .env_selected_task()
                .and_then(|t| self.task_store.get(&t))
                .map(|t| t.members.iter().map(|m| m.path.clone()).collect())
                .unwrap_or_default(),
        };
        let sessions: HashMap<String, String> = job
            .records
            .iter()
            .map(|(n, _, s, _, _)| (n.clone(), s.clone()))
            .collect();
        let gens = (self.envs.settings_gen, self.envs.machine_gen);
        cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_spawn(async move { run_poll(job) }).await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.envs.polling = false;
                ws.env_apply_poll(result, sessions, gens, window, cx);
            });
        })
        .detach();
    }

    fn env_apply_poll(
        &mut self,
        result: PollResult,
        sessions: HashMap<String, String>,
        (settings_gen, machine_gen): (u64, u64),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.envs.has_start = result.has_start.into_iter().collect();
        self.envs.has_compose = result.has_compose.into_iter().collect();
        if machine_gen == self.envs.machine_gen {
            self.envs.machine = result.machine;
        }
        if settings_gen == self.envs.settings_gen {
            self.envs.settings = result.settings;
        }
        // Report changes and records that ended, saved together below:
        // (name, tab, report, ended).
        let mut changes: Vec<(String, u64, Report, bool)> = Vec::new();
        for polled in result.records {
            let Polled {
                name,
                current,
                pid_alive,
                has_pid,
                exit,
                report,
                port_answers: answers,
            } = polled;
            let Some(rec) = self.envs.store.get(&name).cloned() else {
                continue;
            };
            let session = sessions.get(&name).cloned().unwrap_or_default();
            // A Start or Redeploy since the poll began: its files and tab
            // are new, so this result is not about them.
            if crate::tmux::session_name(&rec.pane_key, rec.tab_id) != session
                || !rec.open
                || self.envs.gates.get(&name).is_some_and(Gate::is_held)
            {
                continue;
            }
            // A Start (maybe another instance's) still preparing the folder:
            // the files are the last launch's, so they are never read as
            // this one's. It shows Starting for the grace, then, with no
            // files of its own, Left running.
            if !current {
                let envs = &mut self.envs;
                if launch_grace(&mut envs.launching, &mut envs.grace_spent, &name, rec.tab_id, Instant::now()) {
                    self.envs.live.remove(&name);
                } else {
                    self.envs.live.insert(
                        name.clone(),
                        Live {
                            report: rec.last_report.clone(),
                            ..Live::default()
                        },
                    );
                }
                continue;
            }
            let previous = self.envs.live.get(&name).map(|l| l.runner_alive);
            let runner_alive = match &result.sessions {
                // tmux could not be asked: keep what was last seen.
                None => previous.unwrap_or(pid_alive && exit.is_none()),
                Some(live) => live.contains(&session) && pid_alive && exit.is_none(),
            };
            if let Some(at) = self.envs.launching.get(&name)
                && (has_pid || exit.is_some() || at.elapsed() > LAUNCH_GRACE)
            {
                self.envs.launching.remove(&name);
            }
            // A dead session's tab is dropped, not left as an exited client.
            if !runner_alive
                && !self.envs.launching.contains_key(&name)
                && result.sessions.as_ref().is_some_and(|l| !l.contains(&session))
            {
                self.env_remove_tab(&rec.pane_key, rec.tab_id, cx);
            }
            self.envs.live.insert(
                name.clone(),
                Live {
                    runner_alive,
                    exit,
                    report: report.clone(),
                    port_answers: answers,
                },
            );
            let ended = self.envs.state(&rec) == EnvState::Ended;
            if ended || rec.last_report != report {
                changes.push((name, rec.tab_id, report, ended));
            }
        }
        if !changes.is_empty() {
            let saved = self.envs.store.update(|s| {
                for (name, tab_id, report, ended) in changes {
                    let Some(r) = s.get_mut(&name).filter(|r| r.open && r.tab_id == tab_id) else {
                        continue;
                    };
                    r.last_report = report;
                    if ended {
                        r.open = false;
                        r.outcome = Some(Outcome::Ended);
                    }
                }
            });
            if let Err(e) = saved {
                log::warn!("could not save environments: {e}");
            }
        }
        self.env_forget_closed();
        for (task_id, attempt, code) in result.done {
            let Some(code) = code else { continue };
            // Only the wait this was read for: a setup since (the task
            // archived and restored meanwhile) has a wait of its own.
            let Some(pending) = pending_attempt(&self.envs.pending, &task_id, attempt).cloned() else {
                continue;
            };
            let _ = std::fs::remove_file(&pending.done_file);
            self.env_autostart(
                &task_id,
                pending.repos,
                task_env::SetupOutcome::Exited(code),
                None,
                window,
                cx,
            );
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> EnvRecord {
        EnvRecord {
            name: "oo-t-web".into(),
            task_id: "t".into(),
            task_slug: "t".into(),
            task_name: "T".into(),
            repo: "web".into(),
            worktree: PathBuf::from("/wt"),
            pane_key: "task:t:member:w".into(),
            tab_id: 3,
            retiring: Vec::new(),
            port: 41002,
            opened_at: 0,
            open: true,
            outcome: None,
            has_stop_copy: false,
            last_report: Report::default(),
            last_stop_error: None,
            env: Vec::new(),
            updated: 0,
        }
    }

    #[test]
    fn the_link_is_the_url_else_the_port_while_running() {
        let r = rec();
        let mut report = Report::default();
        assert_eq!(env_link(&r, &report, EnvState::Starting), None);
        assert_eq!(
            env_link(&r, &report, EnvState::Running).as_deref(),
            Some("http://localhost:41002")
        );
        report.url = Some("https://x.dev".into());
        assert_eq!(env_link(&r, &report, EnvState::LeftRunning).as_deref(), Some("https://x.dev"));
        assert_eq!(env_link(&r, &report, EnvState::Disconnected), None, "the tunnel is down");
    }

    #[test]
    fn only_a_web_link_opens() {
        for url in ["http://localhost:41002", "https://x.dev/path?q=1", "HTTPS://X.DEV"] {
            assert_eq!(openable_env_link(url), Some(url), "{url}");
        }
        for url in [
            "file:///Users/me/x.command",
            "ssh://host/repo",
            "mailto:a@b.c",
            "javascript:alert(1)",
            "vscode://file/x",
            "localhost:41002",
            "/preview/index.html",
            "preview/index.html",
            "https:x.dev",
            "https://",
            "http//x.dev",
            "",
        ] {
            assert_eq!(openable_env_link(url), None, "{url} should not open");
        }
    }

    #[test]
    fn approvals_for_several_starts_share_one_prompt() {
        let approval = |name: &str| HookApproval {
            name: name.into(),
            root: PathBuf::from("/r"),
            review: Default::default(),
            allow_unshown: false,
            key: format!("local:{name}"),
            print: "p".into(),
        };
        let (mut prompt, mut waiting) = (None, Vec::new());
        let mut ask = |a, t: &str, repo: &str, auto| {
            ask_to_start(&mut prompt, &mut waiting, a, t, repo, false, auto);
            (prompt.clone(), waiting.clone())
        };
        ask(approval("web"), "t", "web", true);
        let (p, _) = ask(approval("api"), "t", "api", true);
        let p = p.unwrap();
        let names: Vec<&str> = p.repos.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["web", "api"]);
        assert!(matches!(&p.then, AfterTrust::Start { repos, .. } if repos == &["web", "api"]));
        // Asked again for one already in it: no duplicate.
        let (p, _) = ask(approval("api"), "t", "api", true);
        assert_eq!(p.unwrap().repos.len(), 2);
        // Another task's Start waits behind it, a prompt of its own, and
        // joins its own task's waiting prompt.
        ask(approval("web"), "u", "web", false);
        let (p, w) = ask(approval("api"), "u", "api", false);
        assert!(matches!(&p.unwrap().then, AfterTrust::Start { task_id, .. } if task_id == "t"));
        assert_eq!(w.len(), 1);
        assert!(matches!(&w[0].then, AfterTrust::Start { task_id, repos, .. } if task_id == "u" && repos == &["web", "api"]));
        // Answered: the waiting one is shown.
        prompt = None;
        next_prompt(&mut prompt, &mut waiting);
        assert!(matches!(&prompt.as_ref().unwrap().then, AfterTrust::Start { task_id, .. } if task_id == "u"));
        assert!(waiting.is_empty());
        // A setup's prompt goes first; the Start it covered waits for it.
        let setup = HookTrustPrompt {
            repos: vec![approval("web")],
            then: AfterTrust::Setup { autostart: false, starts: false },
        };
        ask_for_setup(&mut prompt, &mut waiting, setup.clone());
        assert!(matches!(prompt.as_ref().unwrap().then, AfterTrust::Setup { .. }));
        assert_eq!(waiting.len(), 1);
        // A newer setup replaces it outright.
        ask_for_setup(&mut prompt, &mut waiting, setup);
        assert_eq!(waiting.len(), 1);
    }

    #[test]
    fn a_setup_status_ends_only_the_wait_it_was_read_for() {
        let wait = |attempt| PendingAutoStart {
            task_id: "t".into(),
            attempt,
            repos: vec!["web".into()],
            done_file: "d".into(),
        };
        // Setup 1's status was read; the task was archived and restored
        // since, and setup 2 waits on the same file.
        let pending = vec![wait(2)];
        assert!(pending_attempt(&pending, "t", 1).is_none(), "setup 1's 0 does not start setup 2's");
        assert!(pending_attempt(&pending, "t", 2).is_some());
        assert!(pending_attempt(&pending, "u", 2).is_none());
    }

    #[test]
    fn an_auto_start_never_starts_over_an_open_record() {
        let mut r = rec();
        assert!(auto_start_refused(true, Some(&r)), "open, maybe by the other instance");
        assert!(!auto_start_refused(false, Some(&r)), "Start on Failed or Left running, and Redeploy");
        r.open = false;
        assert!(!auto_start_refused(true, Some(&r)));
        assert!(!auto_start_refused(true, None));
    }

    #[test]
    fn expiry_reads_in_the_largest_unit() {
        assert_eq!(expires_text(100, 200), "expired");
        assert_eq!(expires_text(200, 200), "expired");
        assert_eq!(expires_text(5 * 3600 + 100, 0), "expires in 5h");
        assert_eq!(expires_text(30, 0), "expires in 1m");
        assert_eq!(expires_text(3 * 86_400, 0), "expires in 3d");
    }

    #[test]
    fn the_rail_tip_counts_running_failed_and_left_running() {
        assert_eq!(rail_tip(0, 0, 0, 0), "Environment");
        assert_eq!(rail_tip(2, 0, 0, 0), "Environment \u{b7} 2 running");
        assert_eq!(rail_tip(0, 0, 0, 1), "Environment \u{b7} 1 left running");
        assert_eq!(rail_tip(1, 0, 0, 1), "Environment \u{b7} 1 running, 1 left running");
        assert_eq!(rail_tip(0, 0, 1, 0), "Environment \u{b7} 1 failed", "failed is not left running");
        assert_eq!(rail_tip(1, 0, 1, 2), "Environment \u{b7} 1 running, 1 failed, 2 left running");
        assert_eq!(rail_tip(0, 1, 0, 0), "Environment \u{b7} 1 disconnected");
        assert_eq!(rail_tip(1, 1, 0, 0), "Environment \u{b7} 1 running, 1 disconnected");
    }

    #[test]
    fn only_the_approved_bytes_are_handed_to_a_start() {
        let a = PathBuf::from("/repo/hooks/start.sh");
        let missing = PathBuf::from("/repo/hooks/gone.sh");
        let bytes = ScriptBytes(vec![(a.clone(), Some(b"approved".to_vec())), (missing.clone(), None)]);
        let scripts = approved_scripts(std::slice::from_ref(&a), &bytes).unwrap();
        assert_eq!(scripts, vec![Script { file_name: "start.sh".into(), bytes: b"approved".to_vec() }]);
        let err = approved_scripts(&[a, missing], &bytes).unwrap_err();
        assert!(err.contains("gone.sh is missing"), "{err}");
    }

    #[cfg(unix)]
    mod stop_job {
        use super::*;
        use std::fs;

        use std::sync::Mutex;

        fn sh(line: &str) -> (String, Vec<String>) {
            ("sh".into(), vec!["-c".into(), line.into()])
        }
        /// Every session a test job ended (tests share it: each uses its
        /// own session names).
        static ENDED: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn ended(name: &str) -> Result<(), String> {
            ENDED.lock().unwrap().push(name.to_string());
            Ok(())
        }
        fn ended_here(pane_key: &str) -> Vec<String> {
            let prefix = crate::tmux::session_name(pane_key, 0);
            let prefix = prefix.trim_end_matches('0');
            ENDED.lock().unwrap().iter().filter(|s| s.starts_with(prefix)).cloned().collect()
        }
        fn still_there(name: &str) -> Result<(), String> {
            Err(format!("its tmux session {name} is still running"))
        }

        /// Record `e` (open on tab 3 of `pane_key`) saved under `tmp`, with
        /// `stop` as its stop copy (none when `None`).
        fn saved(tmp: &Path, pane_key: &str, stop: Option<&str>) -> EnvRecord {
            let files = EnvFiles::new(tmp, "e");
            let src: Vec<Script> = stop
                .map(|b| Script { file_name: "stop.sh".into(), bytes: b.as_bytes().to_vec() })
                .into_iter()
                .collect();
            task_env::copy_stop_script(&src, &files).unwrap();
            let mut r = rec();
            r.name = "e".into();
            r.pane_key = pane_key.into();
            r.worktree = tmp.join("wt");
            r.has_stop_copy = stop.is_some();
            r.env = vec![("WT".into(), tmp.join("wt").to_string_lossy().into_owned())];
            save(tmp, &r);
            r
        }
        fn save(tmp: &Path, r: &EnvRecord) {
            EnvStore::load(tmp).update(|s| s.upsert(r.clone())).unwrap();
        }

        /// A stop job of `r`'s current launch.
        fn job(tmp: &Path, r: &EnvRecord, gate: Gate) -> EnvStopJob {
            let mut job = EnvStopJob::new(tmp, r, gate, false);
            job.launcher = sh;
            job.end_session = ended;
            job
        }

        #[test]
        fn an_archive_waits_for_a_stop_in_flight_and_shares_its_result() {
            let tmp = tempfile::tempdir().unwrap();
            let wt = tmp.path().join("wt");
            fs::create_dir_all(&wt).unwrap();
            fs::write(wt.join("marker"), "still here\n").unwrap();
            let runs = tmp.path().join("runs");
            let stop = format!(
                "#!/bin/sh\nsleep 0.4\necho run >> '{}'\ncat \"$WT/marker\"\n",
                runs.display()
            );
            let r = saved(tmp.path(), "task:a:member:w", Some(&stop));
            let job = job(tmp.path(), &r, Gate::new());
            // Stop is pressed: its run starts.
            let manual = {
                let job = job.clone();
                std::thread::spawn(move || job.run())
            };
            std::thread::sleep(Duration::from_millis(100));
            // The archive gets the same job: it waits for that run, and only
            // then would teardown and git remove the worktree.
            let archive = job.run();
            fs::remove_dir_all(&wt).unwrap();
            assert_eq!(archive, Ok(true), "the stop read the worktree before it went");
            assert_eq!(manual.join().unwrap(), Ok(true));
            assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n", "the stop ran once");
        }

        #[test]
        fn a_stop_waits_for_a_launch_still_setting_up() {
            let tmp = tempfile::tempdir().unwrap();
            let gate = Gate::new();
            let launch = gate.try_hold().unwrap();
            let r = saved(tmp.path(), "task:b:member:w", Some("#!/bin/sh\ncat \"$0.from-launch\"\n"));
            let job = job(tmp.path(), &r, gate);
            let stop = {
                let job = job.clone();
                std::thread::spawn(move || job.run())
            };
            std::thread::sleep(Duration::from_millis(150));
            // The launch writes what the stop needs, then lets go.
            fs::write(job.files.dir.join("stop.sh.from-launch"), "ok\n").unwrap();
            drop(launch);
            assert_eq!(stop.join().unwrap(), Ok(true));
        }

        #[test]
        fn a_start_tab_that_does_not_end_keeps_the_record_open() {
            let tmp = tempfile::tempdir().unwrap();
            // No stop script: ending the session is the whole cleanup.
            let r = saved(tmp.path(), "task:c:member:w", None);
            let mut job = job(tmp.path(), &r, Gate::new());
            job.end_session = still_there;
            let err = job.run().unwrap_err();
            assert!(err.contains("still running"), "{err}");
        }

        #[test]
        fn a_lost_stop_copy_keeps_the_record_open() {
            let tmp = tempfile::tempdir().unwrap();
            let r = saved(tmp.path(), "task:d:member:w", Some("#!/bin/sh\n"));
            let job = job(tmp.path(), &r, Gate::new());
            fs::remove_file(job.files.stop_script()).unwrap();
            assert!(job.run().is_err());
        }

        #[test]
        fn a_relaunch_mid_redeploy_stops_the_original_server() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:f:member:w";
            let runs = tmp.path().join("runs");
            // Launch 3 ran with stop A and is still serving.
            let mut r = saved(tmp.path(), pane, None);
            let files = EnvFiles::new(tmp.path(), "e");
            let a = format!("#!/bin/sh\necho A >> '{}'\n", runs.display());
            let src = [Script { file_name: "stop.sh".into(), bytes: a.into_bytes() }];
            assert!(task_env::stage_stop_script(&src, &files, 3).unwrap());
            files.commit_launch(3, true).unwrap();
            // Redeploy published tab 9 (with no stop script) and the app
            // quit before its launch ended tab 3.
            let old = crate::tmux::session_name(pane, 3);
            r.tab_id = 9;
            r.has_stop_copy = false;
            r.retiring = vec![old.clone()];
            save(tmp.path(), &r);
            // After relaunch, Stop ends both and runs launch 3's own stop.
            assert_eq!(job(tmp.path(), &r, Gate::new()).run(), Ok(true));
            assert_eq!(fs::read_to_string(&runs).unwrap(), "A\n");
            let ended = ended_here(pane);
            assert!(ended.contains(&old), "{ended:?}");
            assert!(ended.contains(&crate::tmux::session_name(pane, 9)), "{ended:?}");
        }

        #[test]
        fn a_stop_of_a_superseded_launch_does_nothing() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:g:member:w";
            let runs = tmp.path().join("runs");
            let stop = format!("#!/bin/sh\necho ran >> '{}'\n", runs.display());
            let mut r = saved(tmp.path(), pane, Some(&stop));
            let stale = job(tmp.path(), &r, Gate::new());
            // The other instance started launch 9 before this stop got the
            // gate: the stop is for launch 3, which that ended.
            r.tab_id = 9;
            save(tmp.path(), &r);
            assert_eq!(stale.run(), Ok(false));
            assert!(!runs.exists(), "no stop script ran");
            assert!(ended_here(pane).is_empty(), "no session was ended");
            // Closed meanwhile: likewise.
            r.open = false;
            save(tmp.path(), &r);
            assert_eq!(job(tmp.path(), &r, Gate::new()).run(), Ok(false));
            assert!(!runs.exists());
        }

        #[test]
        fn an_archive_stops_the_launch_a_failed_start_put_back() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:j:member:w";
            let runs = tmp.path().join("runs");
            let stop = format!("#!/bin/sh\necho ran >> '{}'\n", runs.display());
            let mut r = saved(tmp.path(), pane, Some(&stop));
            // The archive saw launch 9 open, a Start whose launch then never
            // ran: its record went back to launch 3, still serving.
            let mut seen = r.clone();
            seen.tab_id = 9;
            let mut archive = job(tmp.path(), &seen, Gate::new());
            archive.any_launch = true;
            r.tab_id = 3;
            save(tmp.path(), &r);
            assert_eq!(archive.launch(), 9, "before it runs: its own");
            assert_eq!(archive.run(), Ok(true));
            // Its result is about launch 3, the one it stopped.
            assert_eq!(archive.launch(), 3);
            assert_eq!(archive.clone().launch(), 3, "clones share it");
            assert_eq!(fs::read_to_string(&runs).unwrap(), "ran\n");
            assert!(ended_here(pane).contains(&crate::tmux::session_name(pane, 3)));
            assert!(!EnvStore::load(tmp.path()).get("e").unwrap().open);
        }

        /// A launch job of record `name` for launch `tab_id`, its gate held.
        fn launch_job(tmp: &Path, tab_id: u64, previous: Option<EnvRecord>) -> LaunchJob {
            LaunchJob {
                files: EnvFiles::new(tmp, "e"),
                compose_override: None,
                env: Vec::new(),
                worktree: tmp.join("wt"),
                start: Vec::new(),
                stop: Vec::new(),
                port: 0,
                warn_busy: false,
                old_sessions: Vec::new(),
                old_pid: None,
                tab_id,
                session: "s".into(),
                data_dir: tmp.to_path_buf(),
                name: "e".into(),
                previous,
                _hold: Gate::new().hold(GATE_WAIT).unwrap(),
            }
        }

        #[test]
        fn a_launch_that_never_ran_puts_its_record_back_itself() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:m:member:w";
            // Redeploy of launch 3 as launch 9, which never ran.
            let before = saved(tmp.path(), pane, None);
            let mut next = before.clone();
            next.tab_id = 9;
            save(tmp.path(), &next);
            roll_back(&launch_job(tmp.path(), 9, Some(before.clone()))).unwrap();
            let r = EnvStore::load(tmp.path()).get("e").cloned().unwrap();
            assert!(r.open && r.tab_id == before.tab_id, "launch 3 is back, open");
            // A record another launch (or a stop) has since is left alone.
            roll_back(&launch_job(tmp.path(), 9, None)).unwrap();
            assert_eq!(EnvStore::load(tmp.path()).get("e").unwrap().tab_id, before.tab_id);
            // A record this Start made closes again.
            let mut fresh = before.clone();
            fresh.tab_id = 11;
            save(tmp.path(), &fresh);
            roll_back(&launch_job(tmp.path(), 11, None)).unwrap();
            let r = EnvStore::load(tmp.path()).get("e").cloned().unwrap();
            assert!(!r.open && r.outcome == Some(Outcome::Stopped));
        }

        #[test]
        fn an_archive_sharing_a_stop_still_stops_the_launch_put_back() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:k:member:w";
            let runs = tmp.path().join("runs");
            let stop = format!("#!/bin/sh\necho ran >> '{}'\n", runs.display());
            let mut r = saved(tmp.path(), pane, Some(&stop));
            // Stop was pressed for launch 9, then the archive shared it; a
            // failed Redeploy put launch 3 back before the Stop ran.
            let mut seen = r.clone();
            seen.tab_id = 9;
            let manual = job(tmp.path(), &seen, Gate::new());
            let archive = manual.for_end();
            r.tab_id = 3;
            save(tmp.path(), &r);
            assert_eq!(manual.run(), Ok(false), "the Stop is of launch 9 only");
            assert_eq!(archive.run(), Ok(true));
            assert_eq!(archive.launch(), 3);
            assert_eq!(fs::read_to_string(&runs).unwrap(), "ran\n");
            assert!(!EnvStore::load(tmp.path()).get("e").unwrap().open);
            // A Stop that stopped its own launch leaves the archive nothing:
            // the script runs once.
            let tmp = tempfile::tempdir().unwrap();
            let runs = tmp.path().join("runs");
            let stop = format!("#!/bin/sh\necho ran >> '{}'\n", runs.display());
            let r = saved(tmp.path(), pane, Some(&stop));
            let manual = job(tmp.path(), &r, Gate::new());
            let archive = manual.for_end();
            assert_eq!(archive.run(), Ok(true));
            assert_eq!(manual.run(), Ok(true), "one shared run");
            assert_eq!(fs::read_to_string(&runs).unwrap(), "ran\n");
        }

        #[test]
        fn a_stop_closes_its_record_before_another_can_run_it_again() {
            let tmp = tempfile::tempdir().unwrap();
            let pane = "task:i:member:w";
            let runs = tmp.path().join("runs");
            let stop = format!("#!/bin/sh\necho ran >> '{}'\n", runs.display());
            let r = saved(tmp.path(), pane, Some(&stop));
            // Two instances each make a stop of the same launch: separate
            // jobs, one shared gate (as the gate's lock file shares it).
            let gate = Gate::new();
            let here = job(tmp.path(), &r, gate.clone());
            let there = job(tmp.path(), &r, gate);
            assert_eq!(here.run(), Ok(true));
            let rec = EnvStore::load(tmp.path()).get("e").cloned().unwrap();
            assert!(!rec.open && rec.outcome == Some(Outcome::Stopped), "closed by the stop itself");
            assert_eq!(there.run(), Ok(false), "the second finds it closed");
            assert_eq!(fs::read_to_string(&runs).unwrap(), "ran\n", "the stop script ran once");
        }

        #[test]
        fn a_stop_that_cannot_read_the_record_fails() {
            let tmp = tempfile::tempdir().unwrap();
            let r = saved(tmp.path(), "task:h:member:w", None);
            fs::write(EnvStore::path(tmp.path()), "{ broken").unwrap();
            assert!(job(tmp.path(), &r, Gate::new()).run().is_err());
        }
    }

    #[test]
    fn an_archive_from_a_stale_instance_sees_the_other_instances_start() {
        let tmp = tempfile::tempdir().unwrap();
        // This instance loaded before the other one started `oo-t-web`.
        let mut stale = EnvStore::load(tmp.path());
        let mut other = EnvStore::load(tmp.path());
        other.update(|s| s.upsert(rec())).unwrap();
        assert!(stale.open_for_task("t").next().is_none());
        let recs = end_snapshot(&mut stale, "t").unwrap();
        assert_eq!(recs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["oo-t-web"]);
        // No Start of the task is published in the other instance now.
        assert!(other.update(|s| s.is_ending("t")).unwrap());
        assert!(!other.update(|s| s.is_ending("u")).unwrap());
        // An unreadable store ends nothing.
        std::fs::write(EnvStore::path(tmp.path()), "{ broken").unwrap();
        assert!(end_snapshot(&mut stale, "t").is_err());
    }

    #[test]
    fn a_launch_without_files_of_its_own_gets_one_grace() {
        let mut launching = HashMap::new();
        let mut spent = HashMap::new();
        let t0 = Instant::now();
        assert!(launch_grace(&mut launching, &mut spent, "e", 9, t0));
        assert!(launch_grace(&mut launching, &mut spent, "e", 9, t0 + LAUNCH_GRACE));
        // Past it: Left running, and every later poll keeps it so.
        for polls in 1..5u32 {
            let now = t0 + LAUNCH_GRACE + POLL_EVERY * polls;
            assert!(!launch_grace(&mut launching, &mut spent, "e", 9, now), "poll {polls}");
            assert!(!launching.contains_key("e"), "Start is not blocked");
        }
        // A new launch gets its own grace.
        let later = t0 + LAUNCH_GRACE * 3;
        assert!(launch_grace(&mut launching, &mut spent, "e", 12, later));
    }

    #[test]
    fn a_start_on_demand_is_not_started_again_by_setup() {
        let mut pending = vec![
            PendingAutoStart { task_id: "t".into(), attempt: 1, repos: vec!["web".into(), "api".into()], done_file: "d".into() },
            PendingAutoStart { task_id: "u".into(), attempt: 2, repos: vec!["web".into()], done_file: "e".into() },
        ];
        consume_pending(&mut pending, "t", "web");
        assert_eq!(pending[0].repos, vec!["api".to_string()]);
        assert_eq!(pending[1].repos, vec!["web".to_string()], "another task's is kept");
        consume_pending(&mut pending, "t", "api");
        assert_eq!(pending.len(), 1, "nothing left to wait for");
    }

    #[test]
    fn only_a_closed_record_of_a_removed_task_is_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        let mut closed = rec();
        closed.open = false;
        store.update(|s| s.upsert(closed.clone())).unwrap();
        let files = EnvFiles::new(tmp.path(), &closed.name);
        files.create().unwrap();
        // tasks.json still has the task (another instance made it): kept.
        let candidates = vec![(closed.name.clone(), "t".to_string())];
        assert!(forgettable(candidates.clone(), |t| t == "t").is_empty());
        let gone = forgettable(candidates, |_| false);
        // The name was reused by a new task's open record: kept, folder too.
        let mut reused = rec();
        reused.task_id = "new".into();
        store.update(|s| s.upsert(reused)).unwrap();
        let data_dir = tmp.path().to_path_buf();
        assert!(store.update(|s| forget_in(s, &data_dir, &gone)).unwrap().is_empty());
        assert!(files.dir.exists() && store.get(&closed.name).is_some());
        // Still that task's and closed: forgotten with its folder.
        store.update(|s| s.upsert(closed.clone())).unwrap();
        let names = store.update(|s| forget_in(s, &data_dir, &gone)).unwrap();
        assert_eq!(names, vec![closed.name.clone()]);
        assert!(!files.dir.exists() && store.get(&closed.name).is_none());
    }

    #[test]
    fn the_start_tab_names_its_repo_only_among_several() {
        assert_eq!(start_tab_title("web", 1), "Environment");
        assert_eq!(start_tab_title("web", 2), "Environment: web");
    }

    #[test]
    fn members_without_start_scripts_are_one_line() {
        assert_eq!(no_start_line(&[]), None);
        assert_eq!(
            no_start_line(&["web".into(), "api".into()]).as_deref(),
            Some("No start script: web, api")
        );
    }

    #[test]
    fn a_dead_start_session_drops_its_saved_tab() {
        use crate::panes_state::{PanesState, TabRecord, TabRecordKind};
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        store.upsert(rec());
        let mut panes = PanesState::default();
        let wp = panes.worktrees.entry("task:t:member:w".into()).or_default();
        for id in [1, 3] {
            wp.tabs.push(TabRecord { id, kind: TabRecordKind::Shell, title: "x".into() });
        }
        // tmux could not be asked: nothing is dropped.
        assert!(!prune_dead_start_tabs(&mut panes, &store, None));
        // Its session is live: kept.
        let live = vec![crate::tmux::session_name("task:t:member:w", 3)];
        assert!(!prune_dead_start_tabs(&mut panes, &store, Some(&live)));
        // The server was killed: dropped, the other tab kept.
        assert!(prune_dead_start_tabs(&mut panes, &store, Some(&[])));
        let ids: Vec<u64> = panes.worktrees["task:t:member:w"].tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1]);
        // An Ended (closed) record's tab is dropped the same way.
        let mut ended = rec();
        ended.open = false;
        ended.outcome = Some(Outcome::Ended);
        store.upsert(ended);
        let wp = panes.worktrees.get_mut("task:t:member:w").unwrap();
        wp.tabs.push(TabRecord { id: 3, kind: TabRecordKind::Shell, title: "Environment".into() });
        assert!(prune_dead_start_tabs(&mut panes, &store, Some(&[])));
        assert_eq!(panes.worktrees["task:t:member:w"].tabs.len(), 1);
    }
}
