//! Local calendar schedules. The claim is written before creating a task, so
//! two app builds (or a restart in the same minute) cannot dispatch it twice.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use chrono::{Datelike, Local, NaiveDateTime, NaiveTime, TimeZone, Timelike};
use gpui::{Context, Window};
use os_compat::private_fs::PrivateDir;
use serde::{Deserialize, Serialize};
use worktrees::{AgentKind, CreateTaskMember, CreateTaskRequest, Registry, TaskStore};

use super::{
    HarnessWorkspace,
    factory::{self, FactoryStart},
};

const DIRECTORY: &str = "factory-schedules";
const HISTORY_LIMIT: usize = 40;
const MAX_BOOK_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Cadence {
    Daily,
    #[default]
    Weekdays,
    Weekly(chrono::Weekday),
}

impl Cadence {
    fn includes(self, weekday: chrono::Weekday) -> bool {
        match self {
            Self::Daily => true,
            Self::Weekdays => weekday.number_from_monday() <= 5,
            Self::Weekly(day) => weekday == day,
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Daily => "Daily".into(),
            Self::Weekdays => "Weekdays".into(),
            Self::Weekly(day) => format!("Weekly ({day})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ScheduleSpec {
    pub name: String,
    pub repo: PathBuf,
    pub base_ref: String,
    pub workflow: String,
    #[serde(default, rename = "agent", skip_serializing_if = "Option::is_none")]
    pub legacy_agent: Option<AgentKind>,
    pub brief: String,
    pub cadence: Cadence,
    pub time: NaiveTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Schedule {
    pub id: u64,
    pub spec: ScheduleSpec,
    pub paused: bool,
    // A local wall-clock key also deduplicates the repeated hour at DST fall-back.
    last_slot: NaiveDateTime,
    next_occurrence: u64,
    pub history: Vec<Occurrence>,
    // Keep the most recent launch even if repeated skips fill the history.
    last_run: Option<RunLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Occurrence {
    pub number: u64,
    pub at: i64,
    pub manual: bool,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Outcome {
    Starting,
    Started(RunLink),
    Skipped,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RunLink {
    pub run_id: String,
    pub task_slug: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ScheduleBook {
    pub schedules: Vec<Schedule>,
    next_id: u64,
}

impl ScheduleBook {
    pub fn save_spec(
        &mut self,
        editing: Option<u64>,
        spec: ScheduleSpec,
        now: NaiveDateTime,
    ) -> io::Result<u64> {
        if let Some(id) = editing {
            let schedule = self.get_mut(id)?;
            schedule.spec = spec;
            schedule.last_slot = schedule.last_slot.max(now);
            return Ok(id);
        }
        self.next_id += 1;
        let id = self.next_id;
        self.schedules.push(Schedule {
            id,
            spec,
            paused: false,
            last_slot: now,
            next_occurrence: 0,
            history: Vec::new(),
            last_run: None,
        });
        Ok(id)
    }

    pub fn get_mut(&mut self, id: u64) -> io::Result<&mut Schedule> {
        self.schedules
            .iter_mut()
            .find(|schedule| schedule.id == id)
            .ok_or_else(|| io::Error::other("This schedule was removed."))
    }

    pub fn read(data_dir: &Path) -> io::Result<Self> {
        match PrivateDir::open_existing(data_dir, Path::new(DIRECTORY)) {
            Ok(dir) => Self::read_dir(&dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn read_dir(dir: &PrivateDir) -> io::Result<Self> {
        match dir.read_capped("schedules.json", MAX_BOOK_BYTES as u64) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

pub(super) struct ScheduleEdit {
    _lock: ScheduleLock,
    dir: PrivateDir,
    pub book: ScheduleBook,
}

struct ScheduleLock(fs::File);

impl Drop for ScheduleLock {
    fn drop(&mut self) {
        // A child process between fork and exec can still hold a copy of
        // this descriptor. Release the lock without waiting for its close.
        let _ = self.0.unlock();
    }
}

impl ScheduleEdit {
    pub fn try_open(data_dir: &Path) -> io::Result<Option<Self>> {
        let dir = PrivateDir::open_tail(&data_dir.join(DIRECTORY))?;
        let lock = dir.open_lock("schedules.lock")?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                _lock: ScheduleLock(lock),
                book: ScheduleBook::read_dir(&dir)?,
                dir,
            })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.book).map_err(io::Error::other)?;
        if bytes.len() > MAX_BOOK_BYTES {
            return Err(io::Error::other("The Factory schedule file is too large."));
        }
        self.dir.replace("schedules.json", &bytes)
    }
}

impl Schedule {
    pub fn toggle_pause(&mut self, now: NaiveDateTime) {
        self.paused = !self.paused;
        self.last_slot = self.last_slot.max(now);
    }

    fn due(&self, now: NaiveDateTime) -> bool {
        !self.paused
            && self.spec.cadence.includes(now.weekday())
            && self.spec.time.hour() == now.hour()
            && self.spec.time.minute() == now.minute()
            && now.date().and_time(self.spec.time) > self.last_slot
    }

    pub fn next_time(&self, now: chrono::DateTime<Local>) -> Option<chrono::DateTime<Local>> {
        if self.paused {
            return None;
        }
        let start = now.date_naive().max(self.last_slot.date());
        (0..=14).find_map(|days| {
            let date = start.checked_add_days(chrono::Days::new(days))?;
            let slot = date.and_time(self.spec.time);
            if slot <= self.last_slot || !self.spec.cadence.includes(date.weekday()) {
                return None;
            }
            let options = Local.from_local_datetime(&slot);
            options
                .earliest()
                .filter(|time| *time > now)
                .or_else(|| options.latest().filter(|time| *time > now))
        })
    }

    fn claim(&mut self, now: chrono::DateTime<Local>, manual: bool) -> u64 {
        if !manual {
            self.last_slot = now.date_naive().and_time(self.spec.time);
        }
        self.next_occurrence += 1;
        let number = self.next_occurrence;
        self.history.insert(
            0,
            Occurrence {
                number,
                at: now.timestamp(),
                manual,
                outcome: Outcome::Starting,
            },
        );
        self.history.truncate(HISTORY_LIMIT);
        number
    }

    fn finish(&mut self, outcome: Outcome) {
        if let Outcome::Started(link) = &outcome {
            self.last_run = Some(link.clone());
        }
        if let Some(entry) = self.history.first_mut() {
            entry.outcome = outcome;
        }
    }
}

fn branch_for(schedule: u64, occurrence: u64) -> String {
    format!("factory-schedule/{schedule}-{occurrence}")
}

fn run_id_for(schedule: u64, occurrence: u64) -> String {
    format!("schedule-{schedule}-{occurrence}")
}

fn scheduled_run_name(schedule_name: &str, now: chrono::DateTime<Local>) -> String {
    format!("{schedule_name} · {}", now.format("%b %-d, %-I:%M %p"))
}

fn scheduled_task_request(
    spec: &ScheduleSpec,
    repo_name: &str,
    schedule: u64,
    occurrence: u64,
    agent_kind: AgentKind,
) -> CreateTaskRequest {
    let branch = branch_for(schedule, occurrence);
    CreateTaskRequest {
        name: scheduled_run_name(&spec.name, Local::now()),
        slug: branch.replace('/', "-"),
        home_repo: repo_name.to_string(),
        members: vec![CreateTaskMember {
            repo: repo_name.to_string(),
            repo_root: spec.repo.clone(),
            branch,
            base_ref: Some(spec.base_ref.clone()),
        }],
        created_at: super::now_stamp(),
        agent_kind,
    }
}

impl HarnessWorkspace {
    pub(super) fn factory_schedules_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.dispatch_factory_schedules(None, window, cx) {
            Ok(()) => {}
            Err(error) => log::warn!("Factory schedules: {error}"),
        }
    }

    /// Run now is independent of the calendar occurrence and works while paused.
    pub(super) fn dispatch_factory_schedules(
        &mut self,
        manual: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> io::Result<()> {
        let now = Local::now();
        let current = ScheduleBook::read(&self.data_dir)?;
        self.update_schedules_view(&current, cx);
        if manual.is_none()
            && !current
                .schedules
                .iter()
                .any(|s| s.due(now.naive_local()) || interrupted(s))
        {
            return Ok(());
        }
        let Some(mut edit) = ScheduleEdit::try_open(&self.data_dir)? else {
            return if manual.is_some() {
                Err(io::Error::other(
                    "Another openOrchestra window is starting a schedule. Try again shortly.",
                ))
            } else {
                Ok(())
            };
        };
        self.reconcile_schedule_claims(&mut edit)?;
        let due = if let Some(id) = manual {
            edit.book.get_mut(id)?;
            vec![id]
        } else {
            edit.book
                .schedules
                .iter()
                .filter(|s| s.due(now.naive_local()))
                .map(|s| s.id)
                .collect()
        };
        for id in due {
            let schedule = edit.book.get_mut(id)?;
            let active = schedule
                .last_run
                .as_ref()
                .is_some_and(|link| scheduled_run_active(&self.data_dir.join("tasks"), link));
            let number = schedule.claim(now, manual.is_some());
            let spec = schedule.spec.clone();
            edit.save()?;
            let outcome = if active {
                Outcome::Skipped
            } else {
                match self.launch_scheduled_factory(id, number, spec, window, cx) {
                    Ok(link) => Outcome::Started(link),
                    Err(error) => Outcome::Failed(error),
                }
            };
            edit.book.get_mut(id)?.finish(outcome);
            edit.save()?;
        }
        self.update_schedules_view(&edit.book, cx);
        Ok(())
    }

    fn reconcile_schedule_claims(&self, edit: &mut ScheduleEdit) -> io::Result<()> {
        if !edit.book.schedules.iter().any(interrupted) {
            return Ok(());
        }
        let tasks = TaskStore::load(self.data_dir.join("tasks.json"))?;
        for schedule in edit.book.schedules.iter_mut().filter(|s| interrupted(s)) {
            let branch = branch_for(schedule.id, schedule.next_occurrence);
            let id = run_id_for(schedule.id, schedule.next_occurrence);
            let run = tasks
                .tasks()
                .iter()
                .find(|t| t.members.iter().any(|m| m.branch == branch))
                .and_then(|task| {
                    let dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &task.slug);
                    ::factory::load_runs(&dir)
                        .into_iter()
                        .find(|run| run.id == id)
                        .map(|run| RunLink {
                            run_id: run.id,
                            task_slug: task.slug.clone(),
                        })
                });
            schedule.finish(run.map_or_else(
                || Outcome::Failed("openOrchestra closed before the run was recorded.".into()),
                Outcome::Started,
            ));
        }
        edit.save()
    }

    fn launch_scheduled_factory(
        &mut self,
        schedule: u64,
        occurrence: u64,
        spec: ScheduleSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<RunLink, String> {
        self.reload_scheduled_workflows();
        let agent = self.workflow_task_agent(&spec.workflow, spec.legacy_agent.as_ref())?;
        let repos = super::prefs::load_repos(&self.repos_path);
        if !repos.contains(&spec.repo) {
            return Err("The schedule's project is no longer active.".into());
        }
        let repo_name = spec
            .repo
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| spec.repo.to_string_lossy());
        if !self.manager.git().ref_exists(&spec.repo, &spec.base_ref) {
            return Err(format!(
                "The base branch ‘{}’ could not be found.",
                spec.base_ref
            ));
        }
        let req = scheduled_task_request(&spec, &repo_name, schedule, occurrence, agent);
        // The other app build can have created a scheduled task since our last
        // refresh. Start with the current shared records before writing them.
        self.reload_scheduled_tasks().map_err(|e| e.to_string())?;
        let task_id = worktrees::create_task(&mut self.manager, &mut self.task_store, req)
            .map_err(|e| e.to_string())?;
        let task = self.task_store.get(&task_id).expect("new task was stored");
        let task_slug = task.slug.clone();
        if let Err(error) =
            worktrees::write_task_brief(&self.data_dir.join("tasks"), &task_slug, &spec.brief, &[])
        {
            log::warn!("could not write scheduled task brief: {error}");
        }
        if self.repo_roots != repos {
            self.repo_roots = repos;
            self.archived_repos = super::prefs::load_repos(&self.archived_path);
        }
        self.refresh(window, cx);
        let run_id = self.launch_factory_run(
            FactoryStart {
                task_id: &task_id,
                request: &spec.brief,
                workflow: &spec.workflow,
                approvals: Default::default(),
                review_agent: None,
                scheduled_id: Some(run_id_for(schedule, occurrence)),
            },
            window,
            cx,
        )?;
        Ok(RunLink { run_id, task_slug })
    }

    pub(super) fn reload_scheduled_tasks(&mut self) -> io::Result<()> {
        let registry = Registry::load(self.data_dir.join("registry.json"))?;
        let tasks = TaskStore::load(self.data_dir.join("tasks.json"))?;
        self.manager.registry = registry;
        self.task_store = tasks;
        Ok(())
    }

    pub(super) fn reload_scheduled_workflows(&mut self) {
        use super::factory_workflows::{load_workflows, loaded_workflows};
        self.factory.workflows = loaded_workflows(&load_workflows(&self.data_dir));
    }

    pub(super) fn workflow_task_agent(
        &self,
        workflow: &str,
        legacy: Option<&AgentKind>,
    ) -> Result<AgentKind, String> {
        let bp = self
            .factory
            .workflows
            .iter()
            .find(|bp| bp.name == workflow)
            .ok_or_else(|| super::factory_workflows::unlisted_workflow_note(workflow))?;
        let enabled = super::enabled_agents(&self.prefs);
        let installed = |kind: &AgentKind| enabled.contains(kind) && factory::agent_on_path(kind);
        let overridden = |kind: &AgentKind| self.has_command_override(kind);
        let candidates = super::default_enabled_agent(&self.prefs)
            .into_iter()
            .chain(enabled.iter().cloned());
        resolve_schedule_agent(bp, legacy, candidates, &installed, &overridden)
    }
}

fn resolve_schedule_agent(
    bp: &::factory::Blueprint,
    legacy: Option<&AgentKind>,
    defaults: impl IntoIterator<Item = AgentKind>,
    installed: &dyn Fn(&AgentKind) -> bool,
    overridden: &dyn Fn(&AgentKind) -> bool,
) -> Result<AgentKind, String> {
    let validate = |agent: AgentKind| {
        if let Some(reason) = factory::workflow_refusal(bp, &agent, installed, overridden) {
            return Err(reason);
        }
        if factory::factory_supported(&agent) && installed(&agent) && !overridden(&agent) {
            Ok(agent)
        } else {
            Err(format!(
                "{} is unavailable as the Factory task agent",
                super::agent_display(&agent)
            ))
        }
    };
    if let Some(agent) = factory::fixed_task_agent(bp) {
        return validate(agent);
    }
    if let Some(agent) = legacy {
        return validate(agent.clone());
    }
    let mut first_error = None;
    for agent in defaults.into_iter().filter(factory::factory_supported) {
        match validate(agent) {
            Ok(agent) => return Ok(agent),
            Err(reason) => {
                first_error.get_or_insert(reason);
            }
        }
    }
    Err(first_error
        .unwrap_or_else(|| "Enable a Factory-compatible agent in Settings → Agents.".into()))
}

fn interrupted(schedule: &Schedule) -> bool {
    schedule
        .history
        .first()
        .is_some_and(|entry| entry.outcome == Outcome::Starting)
}

fn scheduled_run_active(tasks_root: &Path, link: &RunLink) -> bool {
    let dir = ::factory::runs_dir(tasks_root, &link.task_slug);
    ::factory::load_runs(&dir).iter().any(|run| {
        (run.id == link.run_id || run.parent.as_deref() == Some(&link.run_id)) && run.is_active()
    })
}

/// Use the same approval and copy mechanism as the foreground task setup.
/// The first Factory stage waits for setup, and a failure appears on its run.
pub(super) fn run_factory_setup(
    data_dir: &Path,
    repo: &str,
    env: worktrees::HookEnv,
) -> Result<(), String> {
    use worktrees::{HooksConfig, TaskHooks};

    let (hooks, bytes) = match HooksConfig::load_trusted_bytes(&env.repo_root, data_dir, repo) {
        Ok((hooks, bytes)) => (hooks, bytes),
        Err(worktrees::HooksError::Untrusted { .. }) => {
            if HooksConfig::load(&env.repo_root, data_dir, repo)
                .is_ok_and(|hooks| hooks.setup.is_empty())
            {
                return Ok(());
            }
            return Err(format!(
                "Approve {repo}’s setup scripts before running the workflow."
            ));
        }
        Err(error) => return Err(format!("Could not load setup for {repo} ({error}).")),
    };
    if hooks.setup.is_empty() {
        return Ok(());
    }
    let files = super::actions::tasks::SetupFiles::task(&data_dir.join("tasks"), &env.task_slug);
    let (_, members) = files
        .copy_scripts(
            &TaskHooks::default(),
            &worktrees::ScriptBytes::default(),
            &[(repo.to_string(), env, hooks.setup, bytes)],
        )
        .map_err(|e| format!("Could not prepare setup for {repo} ({e})."))?;
    for (_, env, scripts) in members {
        let copies = HooksConfig {
            setup: scripts.into_iter().map(|script| script.copy).collect(),
            ..Default::default()
        };
        copies
            .run_setup(&worktrees::SystemRunner, &env)
            .map_err(|e| format!("Setup failed for {repo} ({e})."))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, Weekday};

    fn date(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn spec(cadence: Cadence) -> ScheduleSpec {
        ScheduleSpec {
            name: "Dependency audit".into(),
            repo: PathBuf::from("project"),
            base_ref: "origin/main".into(),
            workflow: "Audit".into(),
            legacy_agent: None,
            brief: "Check outdated dependencies.".into(),
            cadence,
            time: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        }
    }

    #[test]
    fn scheduled_run_name_uses_12_hour_ampm_time() {
        let pm = Local
            .from_local_datetime(&date(9, 14, 30))
            .earliest()
            .unwrap();
        assert_eq!(
            scheduled_run_name("Dependency audit", pm),
            "Dependency audit · Dec 9, 2:30 PM"
        );
        let midnight = Local
            .from_local_datetime(&date(9, 0, 5))
            .earliest()
            .unwrap();
        assert_eq!(
            scheduled_run_name("Nightly check", midnight),
            "Nightly check · Dec 9, 12:05 AM"
        );
    }

    #[test]
    fn schedules_follow_fixed_workflow_agents_and_inherit_the_default_where_needed() {
        let fixed = ::factory::Blueprint::builtin_named("Autonomous Request to PR").unwrap();
        let default = || [AgentKind::Pi, AgentKind::Codex];
        let installed = |_: &AgentKind| true;
        let overridden = |_: &AgentKind| false;
        assert_eq!(
            resolve_schedule_agent(
                &fixed,
                Some(&AgentKind::Pi),
                default(),
                &installed,
                &overridden
            )
            .unwrap(),
            AgentKind::ClaudeCode
        );
        let inherited = ::factory::Blueprint::builtin();
        assert_eq!(
            resolve_schedule_agent(&inherited, None, default(), &installed, &overridden).unwrap(),
            AgentKind::Pi
        );
        assert_eq!(
            resolve_schedule_agent(
                &inherited,
                Some(&AgentKind::ClaudeCode),
                default(),
                &installed,
                &overridden
            )
            .unwrap(),
            AgentKind::ClaudeCode
        );
        let missing_codex = |kind: &AgentKind| *kind != AgentKind::Codex;
        assert!(
            resolve_schedule_agent(&fixed, None, default(), &missing_codex, &overridden)
                .unwrap_err()
                .contains("answer_question needs Codex")
        );

        let mut legacy = serde_json::to_value(spec(Cadence::Daily)).unwrap();
        legacy["agent"] = "pi".into();
        let legacy: ScheduleSpec = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.legacy_agent, Some(AgentKind::Pi));
    }

    #[test]
    fn calendar_checks_the_local_minute_and_never_replays_missed_occurrences() {
        let mut book = ScheduleBook::default();
        let id = book
            .save_spec(None, spec(Cadence::Weekdays), date(4, 8, 0))
            .unwrap();
        let schedule = book.get_mut(id).unwrap();
        assert!(schedule.due(date(4, 9, 0))); // Friday
        assert!(!schedule.due(date(4, 9, 1)));
        assert!(!schedule.due(date(5, 9, 0)));
        assert!(schedule.due(date(7, 9, 0)));
        schedule.toggle_pause(date(7, 8, 0));
        assert!(!schedule.due(date(8, 9, 0)));
        schedule.toggle_pause(date(8, 9, 0));
        assert!(
            !schedule.due(date(8, 9, 0)),
            "resuming in the firing minute does not start a run"
        );
        assert!(schedule.due(date(9, 9, 0)));

        book.save_spec(
            Some(id),
            spec(Cadence::Weekly(Weekday::Thu)),
            date(8, 10, 0),
        )
        .unwrap();
        let schedule = book.get_mut(id).unwrap();
        assert!(!schedule.due(date(9, 9, 0)));
        assert!(schedule.due(date(10, 9, 0)));
    }

    #[test]
    fn claiming_persists_before_a_launch_and_excludes_the_other_window() {
        let root = tempfile::tempdir().unwrap();
        let mut edit = ScheduleEdit::try_open(root.path()).unwrap().unwrap();
        let id = edit
            .book
            .save_spec(None, spec(Cadence::Daily), date(7, 8, 0))
            .unwrap();
        let now = Local.from_local_datetime(&date(7, 9, 0)).single().unwrap();
        let schedule = edit.book.get_mut(id).unwrap();
        assert_eq!(schedule.claim(now, true), 1);
        assert!(
            schedule.due(now.naive_local()),
            "Run now does not claim the calendar slot"
        );
        assert_eq!(schedule.claim(now, false), 2);
        edit.save().unwrap();
        assert!(ScheduleEdit::try_open(root.path()).unwrap().is_none());
        drop(edit);

        let mut persisted = ScheduleEdit::try_open(root.path()).unwrap().unwrap();
        let schedule = persisted.book.get_mut(id).unwrap();
        assert!(!schedule.due(now.naive_local()));
        assert!(interrupted(schedule));
        assert_eq!(schedule.history[0].number, 2);
        assert_eq!(schedule.history[0].outcome, Outcome::Starting);
    }

    #[test]
    fn a_scheduled_task_checks_out_the_chosen_base_and_blocks_on_an_active_run() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&project)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        let commit = |message| {
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                message,
            ])
        };
        commit("Main");
        git(&["checkout", "-b", "release"]);
        fs::write(project.join("release.txt"), "release").unwrap();
        git(&["add", "release.txt"]);
        commit("Release");
        git(&["checkout", "main"]);

        let mut spec = spec(Cadence::Daily);
        spec.repo = project;
        spec.base_ref = "release".into();
        let request = scheduled_task_request(&spec, "project", 3, 2, AgentKind::Codex);
        let mut manager = worktrees::Manager::new(
            Registry::new_at(root.path().join("registry.json")),
            worktrees::GitWorktrees::new(worktrees::SystemRunner),
            root.path().join("worktrees"),
        );
        let mut tasks = TaskStore::new_at(root.path().join("tasks.json"));
        let task_id = worktrees::create_task(&mut manager, &mut tasks, request).unwrap();
        let task = tasks.get(&task_id).unwrap();
        assert_eq!(task.agent_kind, AgentKind::Codex);
        assert_eq!(task.members[0].branch, "factory-schedule/3-2");
        assert!(task.members[0].path.join("release.txt").is_file());

        use crate::workspace::factory_workflows::{load_workflows, loaded_workflows};
        let workflows = loaded_workflows(&load_workflows(root.path()));
        let workflow = &workflows[0];
        let tasks_root = root.path().join("tasks");
        fs::create_dir_all(tasks_root.join(&task.slug)).unwrap();
        let link = RunLink {
            run_id: run_id_for(3, 2),
            task_slug: task.slug.clone(),
        };
        let (mut run, _) = ::factory::Run::start(
            &link.run_id,
            &task_id,
            &spec.brief,
            workflow,
            Default::default(),
            "2026-12-08T09:00:00Z",
        );
        let dir = ::factory::runs_dir(&tasks_root, &task.slug);
        run.state = ::factory::RunState::AwaitingApproval {
            stage: workflow.start.clone(),
        };
        ::factory::save_run(&dir, &run).unwrap();
        assert!(scheduled_run_active(&tasks_root, &link));
        run.state = ::factory::RunState::Completed;
        ::factory::save_run(&dir, &run).unwrap();
        assert!(!scheduled_run_active(&tasks_root, &link));
    }

    #[test]
    fn skips_keep_the_previous_run_link_even_after_history_is_trimmed() {
        let mut book = ScheduleBook::default();
        let id = book
            .save_spec(None, spec(Cadence::Daily), date(7, 8, 0))
            .unwrap();
        let schedule = book.get_mut(id).unwrap();
        let now = Local.from_local_datetime(&date(7, 9, 0)).single().unwrap();
        let link = RunLink {
            run_id: run_id_for(id, schedule.claim(now, true)),
            task_slug: "audit".into(),
        };
        schedule.finish(Outcome::Started(link.clone()));
        for _ in 0..=HISTORY_LIMIT {
            schedule.claim(now, true);
            schedule.finish(Outcome::Skipped);
        }
        assert_eq!(schedule.last_run.as_ref(), Some(&link));
        assert_eq!(schedule.history.len(), HISTORY_LIMIT);
        assert!(
            schedule
                .history
                .iter()
                .all(|entry| entry.outcome == Outcome::Skipped)
        );
    }
}
