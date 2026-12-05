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
//! background tasks, and render reads what the poll last saw.

use super::*;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use task_env::{EnvFiles, EnvRecord, EnvSettings, EnvState, EnvStore, Mark, Outcome, Report};
use worktrees::{HookEnv, HooksConfig, HooksError};

/// How many log lines Show output shows when the Start tab is gone.
const OUTPUT_LINES: usize = 40;
/// How long a Start may take to write its runner's pid before the poll
/// judges it like any other record.
const LAUNCH_GRACE: Duration = Duration::from_secs(15);
/// How often the poll runs while anything is open or waiting.
const POLL_EVERY: Duration = Duration::from_secs(2);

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
    pub repos: Vec<String>,
    pub done_file: PathBuf,
}

/// One environment to stop as its task is archived or removed: captured up
/// front, so the background half never touches the workspace.
#[derive(Debug, Clone)]
pub(crate) struct EnvStopJob {
    pub name: String,
    pub files: EnvFiles,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

impl EnvStopJob {
    /// Run the stop copy. Blocking: run off-thread.
    pub(crate) fn run(&self) -> Result<(), String> {
        task_env::run_stop(
            &self.files,
            &self.cwd,
            &self.env,
            task_env::STOP_TIMEOUT,
            worktrees::interactive_login_command,
        )
    }
}

/// The workspace's environments.
pub(crate) struct Envs {
    pub store: EnvStore,
    pub settings: EnvSettings,
    watcher: Option<task_env::EnvWatcher>,
    pub live: HashMap<String, Live>,
    pub stopping: HashSet<String>,
    pub launching: HashMap<String, Instant>,
    pub pending: Vec<PendingAutoStart>,
    /// Rows whose Show output is expanded, with the text shown.
    pub output: HashMap<String, String>,
    /// A per-row note the app adds (a busy port), until the next Start.
    pub notes: HashMap<String, String>,
    /// Which projects have a start script (refreshed by the poll).
    pub has_start: HashMap<String, bool>,
    /// The Left running entry whose Dismiss is being confirmed.
    pub confirm_dismiss: Option<String>,
    polling: bool,
    last_poll: Option<Instant>,
}

impl Envs {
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
            store,
            settings: EnvSettings::load(data_dir),
            watcher,
            live: HashMap::new(),
            stopping: HashSet::new(),
            launching,
            pending: Vec::new(),
            output: HashMap::new(),
            notes: HashMap::new(),
            has_start: HashMap::new(),
            confirm_dismiss: None,
            polling: false,
            last_poll: None,
        }
    }

    /// The state `rec` shows now.
    pub(crate) fn state(&self, rec: &EnvRecord) -> EnvState {
        let live = self.live.get(&rec.name);
        task_env::state(&task_env::StateInput {
            open: rec.open,
            outcome: rec.outcome,
            stopping: self.stopping.contains(&rec.name),
            launching: self.launching.contains_key(&rec.name),
            runner_alive: live.is_some_and(|l| l.runner_alive),
            exit: live.and_then(|l| l.exit),
            report: Some(live.map_or(&rec.last_report, |l| &l.report)),
            port_answers: live.is_some_and(|l| l.port_answers),
            last_stop_failed: rec.last_stop_error.is_some(),
        })
    }

    /// The report `rec` shows: the poll's, or the last one saved.
    pub(crate) fn report<'a>(&'a self, rec: &'a EnvRecord) -> &'a Report {
        self.live.get(&rec.name).map_or(&rec.last_report, |l| &l.report)
    }

    /// The Start tab sessions of open records: quitting leaves them running.
    pub(crate) fn sessions(&self) -> HashSet<String> {
        self.store
            .records
            .iter()
            .filter(|r| r.open)
            .map(|r| crate::tmux::session_name(&r.pane_key, r.tab_id))
            .collect()
    }
}

/// The link a row shows: the reported `url`, else the reserved port once it
/// answers (only while running).
pub(crate) fn env_link(rec: &EnvRecord, report: &Report, state: EnvState) -> Option<String> {
    report.url.clone().or_else(|| {
        (state == EnvState::Running).then(|| format!("http://localhost:{}", rec.port))
    })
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

/// The Environment rail icon's tooltip, for `open` open records of the
/// selection and `left` entries left running from removed tasks.
pub(crate) fn rail_tip(running: usize, left: usize) -> String {
    match (running, left) {
        (0, 0) => "Environment".into(),
        (n, 0) => format!("Environment \u{b7} {n} running"),
        (0, l) => format!("Environment \u{b7} {l} left running"),
        (n, l) => format!("Environment \u{b7} {n} running, {l} left running"),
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

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether nothing listens on `port` on 127.0.0.1 (a bind test).
fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn port_answers(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(200),
    )
    .is_ok()
}

/// Open records whose Start tab session is gone (the tmux server was
/// killed, or the computer restarted): their saved tabs would come back as
/// plain shells titled Environment, so they are dropped from `panes` before
/// any pane restores. `live` is `None` when tmux could not be asked.
pub(crate) fn prune_dead_start_tabs(
    panes: &mut crate::panes_state::PanesState,
    store: &EnvStore,
    live: Option<&[String]>,
) -> bool {
    let Some(live) = live else { return false };
    let mut changed = false;
    for rec in store.records.iter().filter(|r| r.open) {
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
    records: Vec<(String, EnvFiles, String, u16)>,
    done_files: Vec<(String, PathBuf)>,
    repos: Vec<(String, PathBuf)>,
}

/// What one poll found, off the UI thread.
struct PollResult {
    sessions: Option<Vec<String>>,
    /// name → (pid alive, exit, report, port answers)
    records: Vec<(String, bool, Option<i32>, Report, bool, bool)>,
    done: Vec<(String, Option<i32>)>,
    has_start: Vec<(String, bool)>,
}

fn run_poll(job: PollJob) -> PollResult {
    let sessions = crate::tmux::try_live_sessions();
    let records = job
        .records
        .into_iter()
        .map(|(name, files, _session, port)| {
            let pid = files.read_pid();
            let pid_alive = pid.is_some_and(task_env::pid_alive);
            let exit = files.read_exit();
            let report = task_env::parse(&files.read_report());
            let answers = pid_alive && exit.is_none() && report.url.is_none() && port_answers(port);
            (name, pid_alive, exit, report, answers, pid.is_some())
        })
        .collect();
    let done = job
        .done_files
        .into_iter()
        .map(|(task_id, path)| {
            let code = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| task_env::parse_setup_exit(&t));
            (task_id, code)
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
    PollResult {
        sessions,
        records,
        done,
        has_start,
    }
}

/// What a Start does off the UI thread, captured up front.
struct LaunchJob {
    name: String,
    files: EnvFiles,
    env: Vec<(String, String)>,
    worktree: PathBuf,
    start: Vec<PathBuf>,
    stop: Vec<PathBuf>,
    port: u16,
    warn_busy: bool,
    old_session: Option<String>,
    old_pid: Option<u32>,
    session: String,
}

/// Ready the environment's folder and start its runner in a headless tmux
/// session. Returns whether the port was busy. Blocking: run off-thread.
fn launch(job: &LaunchJob) -> Result<bool, String> {
    if let Some(old) = &job.old_session {
        crate::tmux::kill_session(old);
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
    let io = |e: std::io::Error| e.to_string();
    files.create().map_err(io)?;
    let carried = task_env::carry_over(&files.read_report());
    std::fs::write(files.report(), carried).map_err(io)?;
    for stale in [files.exit(), files.pid()] {
        let _ = std::fs::remove_file(stale);
    }
    std::fs::write(files.start_log(), "").map_err(io)?;
    task_env::copy_stop_script(&job.stop, files).map_err(|e| format!("stop copy: {e}"))?;
    task_env::write_runner(&job.env, &job.worktree, &job.start, files).map_err(io)?;
    let busy = job.warn_busy && !port_free(job.port);

    let runner = files.runner().to_string_lossy().into_owned();
    let (program, args) =
        worktrees::interactive_login_command(&format!("sh {}", crate::tmux::shell_quote(&runner)));
    let log = format!(
        "cat >> {}",
        crate::tmux::shell_quote(&files.start_log().to_string_lossy())
    );
    let worktree = job.worktree.to_string_lossy().into_owned();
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
            ";", "set-option", "-w", "-t", &job.session, "remain-on-exit", "on", ";",
            "pipe-pane", "-t", &job.session, "-o", &log,
        ]
        .map(String::from),
    );
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    match crate::tmux::run_bounded(&argv, Duration::from_secs(5)) {
        Some(out) if out.status.success() => Ok(busy),
        Some(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        None => Err("tmux did not answer".into()),
    }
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
        let running = open.iter().filter(|s| **s == EnvState::Running).count();
        let mut mark = task_env::worst(open.iter().copied());
        if left > 0 {
            mark = Some(Mark::Red);
        }
        let tip = rail_tip(running, left + open.iter().filter(|s| task_env::mark(**s) == Some(Mark::Red)).count());
        (open.len() + left, mark, tip)
    }

    /// The members of `task` whose project's switch is on and that have a
    /// start script: what starts with the task.
    pub(crate) fn env_autostart_members(&self, task: &worktrees::Task) -> Vec<String> {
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
                for repo in repos {
                    self.env_start(task_id, &repo, false, window, cx);
                }
            }
            task_env::AutoStart::Wait => {
                if let Some(done_file) = done_file {
                    self.envs.pending.push(PendingAutoStart {
                        task_id: task_id.to_string(),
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
    /// environment on `task_id`.
    pub(crate) fn env_start(
        &mut self,
        task_id: &str,
        repo: &str,
        redeploy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.envs_supported() {
            self.set_error_note(task_env::autostart::NEEDS_TMUX.into());
            cx.notify();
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
        let cfg = match HooksConfig::load_trusted(&repo_root, &self.data_dir, repo) {
            Ok(cfg) => cfg,
            Err(HooksError::Untrusted {
                repo_root,
                scripts,
                key,
                print,
            }) => {
                self.hook_trust = Some(HookTrustPrompt {
                    repos: vec![HookApproval {
                        name: repo.to_string(),
                        root: repo_root,
                        scripts,
                        key,
                        print,
                    }],
                    then: AfterTrust::Start {
                        task_id: task_id.to_string(),
                        repo: repo.to_string(),
                        redeploy,
                    },
                });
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
        let existing = self.envs.store.find(task_id, repo).cloned();
        if let Some(rec) = &existing
            && (self.envs.stopping.contains(&rec.name) || self.envs.launching.contains_key(&rec.name))
        {
            return;
        }
        let name = match &existing {
            Some(rec) => rec.name.clone(),
            None => task_env::env_name(&task.slug, repo, &self.envs.store.names()),
        };
        let Some(port) = task_env::reserve(&mut self.envs.store.ports, &name, port_free) else {
            self.set_error_note(format!("environment {name}: no free port left"));
            cx.notify();
            return;
        };
        let files = EnvFiles::new(&self.data_dir, &name);
        let hook_env = HookEnv {
            repo_root,
            worktree: member.path.clone(),
            branch: member.branch.clone(),
            task_slug: task.slug.clone(),
            task_id: Some(task_id.to_string()),
            home_worktree: task.home_path().map(Path::to_path_buf),
        };
        let mut env: Vec<(String, String)> = hook_env.to_map().into_iter().collect();
        env.extend(task_env::env_vars(&name, port, &files));
        env.sort();

        // The old Start tab closes; its session ends off-thread.
        let old_session = existing
            .as_ref()
            .filter(|r| r.tab_id != 0)
            .map(|r| {
                self.env_remove_tab(&r.pane_key, r.tab_id, cx);
                crate::tmux::session_name(&r.pane_key, r.tab_id)
            });
        let old_pid = files.read_pid();
        let pane_key = a2a_broker::task_member_pane_key(task_id, &member.worktree_id);
        let tab_id = self.next_tab_id();
        let session = crate::tmux::session_name(&pane_key, tab_id);
        let was_open = existing.as_ref().is_some_and(|r| r.open);
        // As the report file: only the id carries over.
        let last_report = Report {
            id: existing.as_ref().and_then(|r| r.last_report.id.clone()),
            ..Report::default()
        };
        self.envs.store.upsert(EnvRecord {
            name: name.clone(),
            task_id: task_id.to_string(),
            task_slug: task.slug.clone(),
            task_name: task.name.clone(),
            repo: repo.to_string(),
            worktree: member.path.clone(),
            pane_key: pane_key.clone(),
            tab_id,
            port,
            opened_at: existing
                .as_ref()
                .filter(|r| r.open)
                .map_or_else(now_secs, |r| r.opened_at),
            open: true,
            outcome: None,
            has_stop_copy: !cfg.stop.is_empty(),
            last_report,
            last_stop_error: None,
            env: env.clone(),
            updated: 0,
        });
        self.env_save();
        self.envs.launching.insert(name.clone(), Instant::now());
        self.envs.live.remove(&name);
        self.envs.notes.remove(&name);
        self.envs.output.remove(&name);
        let job = LaunchJob {
            name: name.clone(),
            files,
            env,
            worktree: member.path.clone(),
            start: cfg.start.clone(),
            stop: cfg.stop.clone(),
            port,
            warn_busy: !redeploy,
            old_session,
            old_pid,
            session: session.clone(),
        };
        let title = start_tab_title(repo, task.members.len());
        let worktree = member.path.clone();
        self.set_note(format!(
            "{} environment {name}…",
            if redeploy { "redeploying" } else { "starting" }
        ));
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_spawn(async move { launch(&job).map(|busy| (job, busy)) }).await;
            let _ = view.update_in(cx, |ws, window, cx| match result {
                Ok((job, busy)) => {
                    if busy {
                        ws.envs.notes.insert(
                            job.name.clone(),
                            format!("port {} is in use by another program", job.port),
                        );
                    }
                    ws.env_attach_tab(&pane_key, tab_id, &session, &title, &worktree, window, cx);
                    ws.set_note(format!("started environment {}", job.name));
                    cx.notify();
                }
                Err(e) => {
                    ws.envs.launching.remove(&name);
                    // Nothing ran: a record this Start opened closes again.
                    if !was_open && let Some(mut rec) = ws.envs.store.get(&name).cloned() {
                        rec.open = false;
                        rec.outcome = Some(Outcome::Stopped);
                        ws.envs.store.upsert(rec);
                        ws.env_save();
                    }
                    ws.set_error_note(format!("environment {name} did not start: {e}"));
                    cx.notify();
                }
            });
        })
        .detach();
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

    /// End `rec`'s Start tab: its session (off-thread) and its tab.
    fn env_end_tab(&mut self, rec: &EnvRecord, cx: &mut Context<Self>) {
        let session = crate::tmux::session_name(&rec.pane_key, rec.tab_id);
        cx.background_spawn(async move { crate::tmux::kill_session(&session) })
            .detach();
        self.env_remove_tab(&rec.pane_key, rec.tab_id, cx);
        if let Some(live) = self.envs.live.get_mut(&rec.name) {
            live.runner_alive = false;
        }
    }

    fn env_save(&mut self) {
        if let Err(e) = self.envs.store.save() {
            log::warn!("could not save environments: {e}");
        }
    }

    /// Redeploy `name`: end its start script and run start again, without
    /// stop, keeping the record and its id.
    pub(crate) fn env_redeploy(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.envs.store.get(name).cloned() else {
            return;
        };
        self.env_start(&rec.task_id, &rec.repo, true, window, cx);
    }

    /// Stop `name` (Retry too): run its stop copy off-thread, then end its
    /// Start tab; close the record on success, else leave it running.
    pub(crate) fn env_stop(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(job) = self.env_stop_job(name) else {
            return;
        };
        self.envs.stopping.insert(name.to_string());
        self.envs.launching.remove(name);
        self.envs.output.remove(name);
        self.set_note(format!("stopping environment {name}…"));
        cx.notify();
        cx.spawn(async move |view, cx| {
            let name = job.name.clone();
            let result = cx.background_spawn(async move { job.run() }).await;
            let _ = view.update(cx, |ws, cx| ws.env_stop_done(&name, result, true, cx));
        })
        .detach();
    }

    /// What stopping `name` needs, when its record is open and not
    /// stopping already.
    fn env_stop_job(&self, name: &str) -> Option<EnvStopJob> {
        let rec = self.envs.store.get(name)?;
        if !rec.open || self.envs.stopping.contains(name) {
            return None;
        }
        Some(EnvStopJob {
            name: name.to_string(),
            files: EnvFiles::new(&self.data_dir, name),
            cwd: rec.worktree.clone(),
            env: rec.env.clone(),
        })
    }

    /// A stop finished: close the record, or leave it running with the
    /// error. `note` says so in the toast (archive and remove fold it into
    /// their own note).
    pub(crate) fn env_stop_done(
        &mut self,
        name: &str,
        result: Result<(), String>,
        note: bool,
        cx: &mut Context<Self>,
    ) {
        self.envs.stopping.remove(name);
        let Some(mut rec) = self.envs.store.get(name).cloned() else {
            return;
        };
        self.env_end_tab(&rec, cx);
        rec.last_report = self.envs.report(&rec).clone();
        match result {
            Ok(()) => {
                rec.open = false;
                rec.outcome = Some(Outcome::Stopped);
                rec.last_stop_error = None;
                self.envs.live.remove(name);
                if note {
                    self.set_note(format!("stopped environment {name}"));
                }
            }
            Err(e) => {
                rec.last_stop_error = Some(e);
                if note {
                    self.set_error_note(format!("environment {name} left running"));
                }
            }
        }
        self.envs.store.upsert(rec);
        self.env_forget_closed();
        self.env_save();
        cx.notify();
    }

    /// A task was removed: its closed records go now, not at the next poll.
    pub(crate) fn env_task_removed(&mut self) {
        let before = self.envs.store.records.len();
        self.env_forget_closed();
        if before != self.envs.store.records.len() {
            self.env_save();
        }
    }

    /// Closed records whose task was removed go, with their folder and port.
    fn env_forget_closed(&mut self) {
        let gone: Vec<String> = self
            .envs
            .store
            .records
            .iter()
            .filter(|r| !r.open && self.task_store.get(&r.task_id).is_none())
            .map(|r| r.name.clone())
            .collect();
        for name in gone {
            self.envs.store.remove(&name);
            self.envs.live.remove(&name);
            if let Err(e) = EnvFiles::new(&self.data_dir, &name).remove() {
                log::warn!("could not remove environment folder {name}: {e}");
            }
        }
    }

    /// Dismiss a Left running entry without running anything (after its
    /// confirmation).
    pub(crate) fn env_dismiss(&mut self, name: &str, cx: &mut Context<Self>) {
        self.envs.confirm_dismiss = None;
        if let Some(mut rec) = self.envs.store.get(name).cloned() {
            rec.open = false;
            rec.outcome = Some(Outcome::Stopped);
            rec.last_stop_error = None;
            self.envs.store.upsert(rec);
            self.env_forget_closed();
            self.env_save();
        }
        self.set_note(format!("dismissed environment {name}"));
        cx.notify();
    }

    /// Show output: the Start tab when it is live, else the log's tail in
    /// the row (toggled).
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
        // After a stop, its log; else the start's.
        let stopped = files.stop_log().is_file()
            && std::fs::metadata(files.stop_log())
                .and_then(|m| m.modified())
                .ok()
                > std::fs::metadata(files.start_log()).and_then(|m| m.modified()).ok();
        let log = if stopped { files.stop_log() } else { files.start_log() };
        let text = task_env::tail_lines(&log, OUTPUT_LINES);
        self.envs.output.insert(
            name.to_string(),
            if text.trim().is_empty() { "(no output)".into() } else { text },
        );
        cx.notify();
    }

    pub(crate) fn env_open(&mut self, url: &str, cx: &mut Context<Self>) {
        cx.open_url(url);
    }

    pub(crate) fn env_copy(&mut self, url: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.to_string()));
        self.set_note("link copied".into());
        cx.notify();
    }

    /// Toggle project `repo`'s Start with the task switch. Not part of the
    /// hooks file, so it asks for no approval.
    pub(crate) fn env_toggle_start_with_task(&mut self, repo: &str, cx: &mut Context<Self>) {
        let on = !self.envs.settings.start_with_task(repo);
        self.envs.settings.set_start_with_task(repo, on);
        if let Err(e) = self.envs.settings.save(&self.data_dir) {
            self.set_error_note(format!("could not save the switch: {e}"));
        }
        cx.notify();
    }

    /// The task is being archived or removed: what to stop first, marked
    /// Stopping. Its pending auto-start goes. An archived task's records
    /// were stopped when it was archived, so removing it stops nothing new.
    pub(crate) fn env_jobs_for_end(&mut self, task_id: &str, archived: bool) -> Vec<EnvStopJob> {
        self.env_drop_pending(task_id);
        if archived {
            return Vec::new();
        }
        let names: Vec<String> = self
            .envs
            .store
            .open_for_task(task_id)
            .map(|r| r.name.clone())
            .collect();
        let jobs: Vec<EnvStopJob> = names.iter().filter_map(|n| self.env_stop_job(n)).collect();
        for job in &jobs {
            self.envs.stopping.insert(job.name.clone());
            self.envs.launching.remove(&job.name);
        }
        jobs
    }

    /// Whether the poll has anything to watch.
    fn env_poll_wanted(&self) -> bool {
        !self.envs.pending.is_empty() || self.envs.store.records.iter().any(|r| r.open)
    }

    /// One tick of the environments loop (every 500 ms): poll when files
    /// changed, every [`POLL_EVERY`] while anything is open or waiting, and
    /// once at launch.
    pub(crate) fn env_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.envs.watcher.as_ref().is_some_and(|w| w.changed());
        if self.envs.polling {
            return;
        }
        let due = self.envs.last_poll.is_none_or(|t| t.elapsed() >= POLL_EVERY);
        if !(changed || (due && (self.env_poll_wanted() || self.envs.last_poll.is_none() || self.prefs.tool_tab == ToolTab::Environment))) {
            return;
        }
        self.envs.polling = true;
        self.envs.last_poll = Some(Instant::now());
        // Another instance's starts and stops.
        self.envs.store.reload();
        let job = PollJob {
            data_dir: self.data_dir.clone(),
            records: self
                .envs
                .store
                .records
                .iter()
                .filter(|r| r.open)
                .map(|r| {
                    (
                        r.name.clone(),
                        EnvFiles::new(&self.data_dir, &r.name),
                        crate::tmux::session_name(&r.pane_key, r.tab_id),
                        r.port,
                    )
                })
                .collect(),
            done_files: self
                .envs
                .pending
                .iter()
                .map(|p| (p.task_id.clone(), p.done_file.clone()))
                .collect(),
            repos: self
                .data
                .repos
                .iter()
                .map(|r| (r.name.clone(), r.repo_root.clone()))
                .collect(),
        };
        let sessions: HashMap<String, String> = job
            .records
            .iter()
            .map(|(n, _, s, _)| (n.clone(), s.clone()))
            .collect();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_spawn(async move { run_poll(job) }).await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.envs.polling = false;
                ws.env_apply_poll(result, sessions, window, cx);
            });
        })
        .detach();
    }

    fn env_apply_poll(
        &mut self,
        result: PollResult,
        sessions: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.envs.has_start = result.has_start.into_iter().collect();
        let mut dirty = false;
        for (name, pid_alive, exit, report, answers, has_pid) in result.records {
            let Some(mut rec) = self.envs.store.get(&name).cloned() else {
                continue;
            };
            let session = sessions.get(&name).cloned().unwrap_or_default();
            // A Start or Redeploy since the poll began: its files and tab
            // are new, so this result is not about them.
            if crate::tmux::session_name(&rec.pane_key, rec.tab_id) != session {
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
            if rec.last_report != report {
                rec.last_report = report.clone();
                self.envs.store.upsert(rec.clone());
                dirty = true;
            }
            self.envs.live.insert(
                name.clone(),
                Live {
                    runner_alive,
                    exit,
                    report,
                    port_answers: answers,
                },
            );
            if self.envs.state(&rec) == EnvState::Ended {
                rec.open = false;
                rec.outcome = Some(Outcome::Ended);
                self.envs.store.upsert(rec);
                dirty = true;
            }
        }
        let before = self.envs.store.records.len();
        self.env_forget_closed();
        dirty |= before != self.envs.store.records.len();
        if dirty {
            self.env_save();
        }
        for (task_id, code) in result.done {
            let Some(code) = code else { continue };
            let Some(pending) = self.envs.pending.iter().find(|p| p.task_id == task_id).cloned() else {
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
    fn the_rail_tip_counts_running_and_left_running() {
        assert_eq!(rail_tip(0, 0), "Environment");
        assert_eq!(rail_tip(2, 0), "Environment \u{b7} 2 running");
        assert_eq!(rail_tip(0, 1), "Environment \u{b7} 1 left running");
        assert_eq!(rail_tip(1, 1), "Environment \u{b7} 1 running, 1 left running");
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
    }
}
