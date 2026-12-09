//! Disk layout for runs and stage folders, and probing a stage's result file.
//!
//! No clock and no randomness: ordering comes from `Run::created_at`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use os_compat::private_fs::PrivateDir;

use crate::blueprint::{is_plain_stage_name, Blueprint, BlueprintError, STAGE_AGENTS};
use crate::result::{parse_result, StageResult};
use crate::run::{Run, RunState};

/// `<tasks_root>/<slug>/factory`.
pub fn runs_dir(tasks_root: &Path, task_slug: &str) -> PathBuf {
    tasks_root.join(task_slug).join("factory")
}

/// Run `run_id`'s folder, opened (made 0700 when missing) without
/// following a link at it or at `runs_dir`: both sit in the task's folder,
/// where agents can write. The task folder holding `runs_dir` is trusted.
fn open_run_dir(runs_dir: &Path, run_id: &str) -> io::Result<PrivateDir> {
    PrivateDir::open_tail(runs_dir)?.subdir(run_id)
}

/// Atomically write `<runs_dir>/<run.id>/run.json` (mode 0600).
pub fn save_run(runs_dir: &Path, run: &Run) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(run).map_err(io::Error::other)?;
    open_run_dir(runs_dir, &run.id)?.replace("run.json", &json)
}

/// Atomically write the run's own complete blueprint to
/// `<runs_dir>/<run_id>/blueprint.yaml` (mode 0600).
pub fn save_blueprint_snapshot(runs_dir: &Path, run_id: &str, bp: &Blueprint) -> io::Result<()> {
    open_run_dir(runs_dir, run_id)?.replace("blueprint.yaml", bp.to_yaml().as_bytes())
}

/// The most a run's blueprint snapshot may hold. A snapshot carries its
/// workflow's prompts inline, so it may be larger than the workflow's own
/// files ([`crate::MAX_WORKFLOW_BYTES`]) once written as YAML.
pub const MAX_SNAPSHOT_BYTES: u64 = 8 * crate::MAX_WORKFLOW_BYTES;

/// The run's blueprint snapshot. `Ok(None)` when there is none; any other
/// read problem, or a snapshot that does not parse (including one that
/// points at a `file:` prompt, since a snapshot is self-contained), is an error.
pub fn load_blueprint_snapshot(
    runs_dir: &Path,
    run_id: &str,
) -> Result<Option<Blueprint>, BlueprintError> {
    let read = open_existing_run_dir(runs_dir, run_id)
        .and_then(|dir| read_capped(&dir, "blueprint.yaml", MAX_SNAPSHOT_BYTES));
    let text = match read {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(BlueprintError::Yaml(e.to_string())),
    };
    let no_files = |path: &str| {
        Err(io::Error::other(format!(
            "a blueprint snapshot cannot read {path}"
        )))
    };
    Blueprint::parse(&text, &no_files).map(Some)
}

/// The runs folder, opened as it is: never made, and not followed if it
/// is a link (its parent, the task's folder, is trusted).
fn open_existing_runs_dir(runs_dir: &Path) -> io::Result<PrivateDir> {
    let parent = runs_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = runs_dir.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{} names no folder", runs_dir.display()))
    })?;
    PrivateDir::open_existing(parent, Path::new(name))
}

/// The runs folder as [`open_existing_runs_dir`] opens it, for listing and
/// removing run folders without following a link.
pub fn existing_runs_dir(runs_dir: &Path) -> io::Result<PrivateDir> {
    open_existing_runs_dir(runs_dir)
}

/// Run `run_id`'s folder, opened to read as [`open_existing_runs_dir`] is:
/// a missing one is `NotFound`, a link an error.
fn open_existing_run_dir(runs_dir: &Path, run_id: &str) -> io::Result<PrivateDir> {
    open_existing_runs_dir(runs_dir)?.existing_subdir(run_id)
}

/// The text of the plain file `name` in `dir` ([`PrivateDir::read_capped`]:
/// a link is not followed, a pipe is refused without waiting), read up to
/// `cap` bytes: past that, or when it is not valid UTF-8, an error says so.
fn read_capped(dir: &PrivateDir, name: &str, cap: u64) -> io::Result<String> {
    let bytes = dir.read_capped(name, cap).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is over {} MB", dir.path().join(name).display(), cap / (1024 * 1024)),
        ),
        _ => e,
    })?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// `<runs_dir>/<run_id>/<stage>-<attempt>/prompt.md`: the copy of a stage's
/// prompt kept with the run (the one under the stage's cwd is scratch).
pub fn kept_prompt_path(runs_dir: &Path, run_id: &str, stage: &str, attempt: u32) -> PathBuf {
    runs_dir
        .join(run_id)
        .join(format!("{stage}-{attempt}"))
        .join("prompt.md")
}

/// Write the kept copy of a stage prompt, creating its folder.
pub fn keep_prompt(
    runs_dir: &Path,
    run_id: &str,
    stage: &str,
    attempt: u32,
    prompt: &str,
) -> io::Result<PathBuf> {
    let path = kept_prompt_path(runs_dir, run_id, stage, attempt);
    open_run_dir(runs_dir, run_id)?
        .subdir(format!("{stage}-{attempt}"))?
        .replace("prompt.md", prompt.as_bytes())?;
    Ok(path)
}

/// An exclusive lease on a run's `run.lock` file.
///
/// Explicitly unlocks on drop: on Unix, a child process between `fork` and
/// `exec` can briefly hold a duplicate of the open file description, which
/// would keep `flock` alive past `close` without an explicit `unlock`.
#[derive(Debug)]
pub struct RunLease(fs::File);

impl Drop for RunLease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// This process's lease on run `run_id`: an exclusive lock on
/// `<runs_dir>/<run_id>/run.lock`, held while the returned lease stays
/// alive. `Ok(None)` when another holder (another app instance) has it.
/// `run.json` itself is replaced on every save, so it cannot carry a lock.
pub fn lease_run(runs_dir: &Path, run_id: &str) -> io::Result<Option<RunLease>> {
    let file = open_run_dir(runs_dir, run_id)?.open_lock("run.lock")?;
    match file.try_lock() {
        Ok(()) => Ok(Some(RunLease(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Whether another holder has the lease on run `run_id`, probed by taking
/// the lock and letting it go at once. `false` when the run has no lock
/// file (it was never leased). A lease this process holds through
/// [`lease_run`] also reads as `true`, so ask only about runs it does not
/// hold. The run's folder and its lock are opened as [`load_runs`] reads
/// them: a link at the runs folder, the run's folder or `run.lock` is not
/// followed, and a lock that is not a plain file of its own (a pipe, which
/// is never waited on, or a hard link) is an error.
pub fn run_locked_elsewhere(runs_dir: &Path, run_id: &str) -> io::Result<bool> {
    let opened = open_existing_run_dir(runs_dir, run_id).and_then(|dir| dir.open_read("run.lock"));
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        // Unlock explicitly so a concurrent fork/exec child cannot keep the
        // probe lock alive after `file` closes.
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Whether run `run_id` has a `run.json` under `runs_dir`, looked at
/// without following a link (one there counts as something there). `false`
/// only when the runs folder, the run's folder or the file is missing; a
/// link at either folder, or another problem, is an error.
pub fn run_saved(runs_dir: &Path, run_id: &str) -> io::Result<bool> {
    match open_existing_run_dir(runs_dir, run_id) {
        Ok(dir) => Ok(dir.exists("run.json")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The most a run's `run.json` may hold; a larger one is skipped. A run
/// with many attempts takes a few hundred KB.
pub const MAX_RUN_BYTES: u64 = 16 * 1024 * 1024;

/// Every readable run under `runs_dir`, oldest first. Unreadable or
/// unparsable entries are skipped (a link at the runs folder, a run's
/// folder or its `run.json` is not followed, and a `run.json` over
/// [`MAX_RUN_BYTES`] is not read), and so is a run that is not safe to act
/// on ([`run_problem`]) or does not sit in the folder of its own id.
pub fn load_runs(runs_dir: &Path) -> Vec<Run> {
    let Ok(dir) = open_existing_runs_dir(runs_dir) else {
        return Vec::new();
    };
    let Ok(names) = dir.names() else {
        return Vec::new();
    };
    let mut runs: Vec<Run> = names
        .into_iter()
        .filter_map(|name| {
            let bytes = dir.existing_subdir(&name).ok()?.read_capped("run.json", MAX_RUN_BYTES).ok()?;
            let run = serde_json::from_slice::<Run>(&bytes).ok()?;
            let plain = run_problem(&run).is_none() && name == run.id.as_str();
            (plain && pr_links_problem(runs_dir, &run).is_none()).then_some(run)
        })
        .collect();
    runs.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    runs
}

/// Why a run read from disk is not safe to act on: `run.json` is a file
/// any same-user process (the run's own agent included) can rewrite, and
/// its id and stage names go into paths, its refs into git's argv. `None`
/// when every one is plain.
fn run_problem(run: &Run) -> Option<String> {
    let plain = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    // A ref git reads as a ref: not an option, no space or control char.
    let git_ref = |s: &str| {
        !s.is_empty() && !s.starts_with('-') && !s.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    if !plain(&run.id) {
        return Some(format!("run id {:?}", run.id));
    }
    if let Some(parent) = run.parent.as_deref().filter(|p| !plain(p)) {
        return Some(format!("parent run id {parent:?}"));
    }
    let state_stage = match &run.state {
        RunState::Running { stage }
        | RunState::AwaitingApproval { stage }
        | RunState::NeedsYou { stage, .. }
        | RunState::Failed { stage, .. }
        | RunState::Limited { stage, .. } => Some(stage),
        RunState::Completed | RunState::Split { .. } | RunState::Queued { .. } | RunState::Held { .. } => None,
    };
    let stages = state_stage.into_iter().chain(run.attempts.iter().map(|a| &a.stage));
    if let Some(stage) = stages.into_iter().find(|s| !is_plain_stage_name(s)) {
        return Some(format!("stage {stage:?}"));
    }
    for (what, r) in [("base", &run.base), ("cut_from", &run.cut_from)] {
        if let Some(r) = r.as_deref().filter(|r| !git_ref(r)) {
            return Some(format!("{what} {r:?}"));
        }
    }
    // Per-run approval marks name stages, as the app writes them.
    if let Some(stage) = run.approvals.keys().find(|s| !is_plain_stage_name(s)) {
        return Some(format!("approval mark {stage:?}"));
    }
    // Every agent the run names, which the app may launch (an attempt's
    // switch) or match against one: a factory agent kind, as a workflow
    // names it, never `other`, which is no kind of its own.
    let limited = match &run.state {
        RunState::Limited { agent, .. } => Some(agent),
        _ => None,
    };
    let agents = run
        .attempts
        .iter()
        .filter_map(|a| a.switch.as_ref())
        .flat_map(|s| [&s.from, &s.to])
        .chain(limited)
        .chain(run.parked_on.as_ref().map(|p| &p.agent));
    if let Some(agent) = agents.into_iter().find(|a| !is_agent_kind(a)) {
        return Some(format!("agent {agent:?}"));
    }
    None
}

/// Whether `name` is an agent kind a workflow stage may name
/// ([`STAGE_AGENTS`]), not counting `other`.
fn is_agent_kind(name: &str) -> bool {
    name != "other" && STAGE_AGENTS.contains(&name)
}

/// Whether `url` is a web link to a pull request: exactly
/// `http(s)://<host>/<owner>/<name>/pull/<number>` (a trailing `/` allowed),
/// with a plain host (letters, digits, `.` `-` and a `:port`, not starting
/// with `.` or `-`), a plain owner
/// and name (letters, digits and `.` `_` `-`, not all dots) and an all-digit
/// number; or `#<n>`, what the app records for a PR gh gave no URL for.
/// Which repository the link names is not checked here: a run does not
/// record its task's repository.
fn is_pr_link(url: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(n) = url.strip_prefix('#') {
        return digits(n);
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let host_ok = |h: &str| {
        let (name, port_ok) = match h.split_once(':') {
            Some((name, port)) => (name, digits(port)),
            None => (h, true),
        };
        port_ok
            && !name.is_empty()
            && !name.starts_with(['-', '.'])
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    };
    let part_ok = |p: &str| {
        !p.is_empty()
            && !p.bytes().all(|b| b == b'.')
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [host, owner, name, "pull", number] => {
            web && host_ok(host) && part_ok(owner) && part_ok(name) && digits(number)
        }
        _ => false,
    }
}

/// Why `run`'s record of its PR is not safe to act on: an app (foreman)
/// stage's `pr_url` output, which the app hands to `gh` and opens, that is
/// not a web PR link ([`is_pr_link`]). Which stages are the app's is read
/// from the run's snapshot, only when some attempt recorded such a value
/// (a run whose snapshot can't be read then can't be cleared). `None` when
/// every one is a PR link, or recorded by an agent stage.
fn pr_links_problem(runs_dir: &Path, run: &Run) -> Option<String> {
    let suspect: Vec<&str> = run
        .attempts
        .iter()
        .filter_map(|a| match &a.result {
            Some(StageResult::Done { outputs, .. }) => {
                let url = outputs.get("pr_url")?;
                let link = url.as_str().is_some_and(|u| u.is_empty() || is_pr_link(u));
                (!link).then_some(a.stage.as_str())
            }
            _ => None,
        })
        .collect();
    if suspect.is_empty() {
        return None;
    }
    let bp = match load_blueprint_snapshot(runs_dir, &run.id) {
        Ok(Some(bp)) => bp,
        _ => return Some("a PR link it can't check".to_string()),
    };
    suspect
        .into_iter()
        .find(|stage| bp.stage(stage).is_some_and(|s| bp.is_foreman(s)))
        .map(|stage| format!("the PR link of stage {stage:?}"))
}

/// `<cwd>/.harness/factory/<run_id>/<stage>-<attempt>`.
pub fn stage_dir(stage_cwd: &Path, run_id: &str, stage: &str, attempt: u32) -> PathBuf {
    stage_cwd
        .join(".harness")
        .join("factory")
        .join(run_id)
        .join(format!("{stage}-{attempt}"))
}

/// Create the stage folder `dir` (a [`stage_dir`] of `stage_cwd`), write
/// `prompt.md`, drop any stale `result.json`. Returns
/// `(prompt_path, result_path)`.
pub fn prepare_stage_dir(
    stage_cwd: &Path,
    dir: &Path,
    prompt: &str,
) -> io::Result<(PathBuf, PathBuf)> {
    // A repo can commit `.harness` or a folder in it as a link: refuse every
    // one between `.harness` and `dir`, so nothing is written out of the
    // worktree through it.
    let harness = stage_cwd.join(".harness");
    let inside: Vec<&Path> = dir
        .ancestors()
        .filter(|a| a.starts_with(&harness) && *a != harness)
        .collect();
    if inside.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not under {}", dir.display(), harness.display()),
        ));
    }
    crate::skills::no_links_in_harness(stage_cwd, &inside)?;
    // Every folder from the worktree down is opened without following a
    // link (one swapped in after the check above included), and the files
    // are made in the open folder.
    let rel = dir.strip_prefix(stage_cwd).map_err(io::Error::other)?;
    let folder = PrivateDir::open(stage_cwd, rel)?;
    let prompt_path = dir.join("prompt.md");
    let result_path = dir.join("result.json");
    // Whatever is at `prompt.md` goes (a link itself, not its target), and
    // the prompt is a new file: `create_new` follows no link put back since.
    folder.remove_file("prompt.md")?;
    folder
        .create_new("prompt.md", 0o600)?
        .write_all(prompt.as_bytes())?;
    folder.remove_file("result.json")?;
    Ok((prompt_path, result_path))
}

/// Write `bytes` to the file at `path` in a stage folder (or anywhere in a
/// worktree's `.harness`), private: every folder from the worktree down is
/// opened without following a link (missing ones are made 0700), and the
/// file is replaced inside the open folder. Outside a `.harness`, the
/// file's folder is opened that way from its parent.
pub fn write_stage_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new(""));
    let harness = parent
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == ".harness"));
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{} names no file", path.display()))
    })?;
    let dir = match harness.and_then(Path::parent) {
        Some(worktree) => {
            let rel = parent.strip_prefix(worktree).map_err(io::Error::other)?;
            PrivateDir::open(worktree, rel)?
        }
        None => PrivateDir::open_tail(parent)?,
    };
    dir.replace(name, bytes)
}

/// The most a stage's `result.json` may hold; a larger one is an error.
pub const MAX_RESULT_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a result file only once it has stopped changing between polls, so a
/// file an agent writes in several steps is not parsed half-written.
#[derive(Debug, Default)]
pub struct ResultProbe {
    last: Option<(u64, SystemTime)>,
}

impl ResultProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn poll(&mut self, result_path: &Path) -> Option<Result<StageResult, String>> {
        // An empty file is no result yet: an agent creates the file before it
        // writes it, and reading it would spend the attempt's one correction.
        // A link at the file is not followed, for the stamp or the read.
        let Some(meta) = fs::symlink_metadata(result_path).ok().filter(|m| m.len() > 0) else {
            self.last = None;
            return None;
        };
        let stamp = (
            meta.len(),
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        );
        if self.last != Some(stamp) {
            self.last = Some(stamp);
            return None;
        }
        self.last = None;
        let read = os_compat::private_fs::read_regular_capped(result_path, MAX_RESULT_BYTES)
            .and_then(|b| String::from_utf8(b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)));
        Some(match read {
            Ok(text) => parse_result(&text),
            Err(e) => Err(format!("cannot read {}: {e}", result_path.display())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::RunState;

    fn run(id: &str, created: &str) -> Run {
        Run {
            id: id.into(),
            task_id: "t".into(),
            request: "r".into(),
            blueprint: "bp".into(),
            created_at: created.into(),
            state: RunState::Completed,
            attempts: vec![],
            pending_note: None,
            approvals: Default::default(),
            snapshot_late: false,
            paused: false,
            extra_rounds: Default::default(),
            attempts_at_retry: 0,
            parent: None,
            item: None,
            inherited: Default::default(),
            idea_request: None,
            base: None,
            cut_from: None,
            limit_streak: 0,
            limit_continued_at: None,
            parked_on: None,
            held: None,
            skill_review: None,
            linear_posted: Vec::new(),
            marked_done_at: None,
            git_config: None,
            git_config_refused_at: None,
        }
    }

    #[test]
    fn runs_dir_layout() {
        assert_eq!(
            runs_dir(Path::new("/tasks"), "fix"),
            PathBuf::from("/tasks/fix/factory")
        );
    }

    #[test]
    fn save_then_load_round_trips_and_skips_garbage() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let b = run("b", "2026-01-02");
        let a = run("a", "2026-01-01");
        save_run(dir, &b).unwrap();
        save_run(dir, &a).unwrap();
        save_run(dir, &b).unwrap();
        fs::create_dir_all(dir.join("bad")).unwrap();
        fs::write(dir.join("bad/run.json"), "{nope").unwrap();
        fs::create_dir_all(dir.join("empty")).unwrap();
        fs::write(dir.join("stray.txt"), "x").unwrap();
        assert_eq!(load_runs(dir), vec![a, b]);
        assert!(load_runs(&dir.join("missing")).is_empty());
        let leftovers = fs::read_dir(dir.join("a")).unwrap().count();
        assert_eq!(leftovers, 1);
    }

    #[test]
    fn a_probe_sees_another_holders_lease_and_leaves_none_behind() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!run_locked_elsewhere(tmp.path(), "r1").unwrap());
        assert!(!tmp.path().join("r1").exists(), "probing creates nothing");
        let held = lease_run(tmp.path(), "r1").unwrap();
        assert!(held.is_some());
        assert!(run_locked_elsewhere(tmp.path(), "r1").unwrap());
        drop(held);
        assert!(!run_locked_elsewhere(tmp.path(), "r1").unwrap());
        // The probe let go of the lock: the run can still be leased.
        assert!(lease_run(tmp.path(), "r1").unwrap().is_some());
    }

    #[test]
    fn a_run_has_one_lease_holder_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let first = lease_run(tmp.path(), "r1").unwrap();
        assert!(first.is_some());
        // A second handle, as another app instance would open it.
        assert!(lease_run(tmp.path(), "r1").unwrap().is_none());
        // Another run's lease is separate.
        assert!(lease_run(tmp.path(), "r2").unwrap().is_some());
        drop(first);
        assert!(lease_run(tmp.path(), "r1").unwrap().is_some());
        // The lock file sits next to run.json and is not a run.
        save_run(tmp.path(), &run("r1", "2026-01-01")).unwrap();
        assert_eq!(load_runs(tmp.path()).len(), 1);
    }

    #[test]
    fn load_runs_drops_runs_that_would_escape_or_inject() {
        use crate::run::StageAttempt;
        let tmp = tempfile::tempdir().unwrap();
        let attempt = |stage: &str| StageAttempt {
            stage: stage.into(),
            attempt: 1,
            started_at: "2026-01-01".into(),
            finished_at: None,
            inputs: Default::default(),
            result: None,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: vec![],
            review_answers: vec![],
            verified_change: None,
            switch: None,
        };
        // Written the way a hand-edited (or agent-edited) file would be:
        // into a folder of any name, whatever `id` it claims.
        let put = |dir: &str, run: &Run| {
            let dir = tmp.path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("run.json"), serde_json::to_vec(run).unwrap()).unwrap();
        };
        put("run-1", &run("run-1", "2026-01-01"));
        put("elsewhere", &run("../../escape", "2026-01-02"));
        put("run-2", &run("run-3", "2026-01-03"));
        let mut bad_state = run("run-4", "2026-01-04");
        bad_state.state = RunState::Running { stage: "../x".into() };
        put("run-4", &bad_state);
        let mut bad_attempt = run("run-5", "2026-01-05");
        bad_attempt.attempts.push(attempt("a/b"));
        put("run-5", &bad_attempt);
        let mut bad_base = run("run-6", "2026-01-06");
        bad_base.base = Some("--upload-pack=evil".into());
        put("run-6", &bad_base);
        let mut bad_cut = run("run-7", "2026-01-07");
        bad_cut.cut_from = Some("-x".into());
        put("run-7", &bad_cut);
        let mut bad_parent = run("run-8", "2026-01-08");
        bad_parent.parent = Some("../run-1".into());
        put("run-8", &bad_parent);
        let mut good = run("run-9", "2026-01-09");
        good.state = RunState::Running { stage: "implement".into() };
        good.attempts.push(attempt("triage"));
        good.base = Some("factory/item-1".into());
        good.parent = Some("run-1".into());
        put("run-9", &good);
        let ids: Vec<String> = load_runs(tmp.path()).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1", "run-9"]);
    }

    #[test]
    fn load_runs_drops_runs_with_an_approval_mark_that_is_not_a_stage_name() {
        let tmp = tempfile::tempdir().unwrap();
        let put = |run: &Run| {
            let dir = tmp.path().join(&run.id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("run.json"), serde_json::to_vec(run).unwrap()).unwrap();
        };
        for (id, key) in [("run-1", "spec"), ("run-2", "../x"), ("run-3", "a/b"), ("run-4", ""), ("run-5", "a b")] {
            let mut r = run(id, &format!("2026-01-0{}", &id[4..]));
            r.approvals.insert(key.to_string(), false);
            put(&r);
        }
        let ids: Vec<String> = load_runs(tmp.path()).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1"]);
    }

    /// A built-in workflow with an `open_pr` stage, and that stage's name
    /// and an agent stage's.
    fn pr_workflow() -> (Blueprint, String, String) {
        let bp = Blueprint::builtins()
            .into_iter()
            .find(|bp| bp.stages.values().any(|s| s.does == Some(crate::ForemanJob::OpenPr)))
            .expect("a built-in workflow opens a PR");
        let open = bp.stages.values().find(|s| s.does == Some(crate::ForemanJob::OpenPr)).unwrap();
        let agent = bp.stages.values().find(|s| !bp.is_foreman(s)).unwrap();
        let (open, agent) = (open.name.clone(), agent.name.clone());
        (bp, open, agent)
    }

    fn done_with_pr(stage: &str, url: serde_json::Value) -> crate::run::StageAttempt {
        crate::run::StageAttempt {
            stage: stage.into(),
            attempt: 1,
            started_at: "2026-01-01".into(),
            finished_at: None,
            inputs: Default::default(),
            result: Some(StageResult::Done {
                next: None,
                outputs: [("pr_url".to_string(), url)].into_iter().collect(),
            }),
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: vec![],
            review_answers: vec![],
            verified_change: None,
            switch: None,
        }
    }

    #[test]
    fn load_runs_drops_runs_whose_app_stage_recorded_a_pr_link_that_is_not_a_web_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let (bp, open, agent) = pr_workflow();
        let put = |id: &str, stage: &str, url: serde_json::Value| {
            let mut r = run(id, &format!("2026-01-0{}", &id[4..]));
            r.attempts.push(done_with_pr(stage, url));
            save_run(tmp.path(), &r).unwrap();
            save_blueprint_snapshot(tmp.path(), id, &bp).unwrap();
        };
        put("run-1", &open, serde_json::json!("https://github.com/o/r/pull/7"));
        put("run-2", &open, serde_json::json!("file:///tmp/x"));
        put("run-3", &open, serde_json::json!("--repo=o/r"));
        put("run-4", &open, serde_json::json!("https://github.com/o/r/pull/7 extra"));
        put("run-5", &open, serde_json::json!(7));
        // An agent stage's own output of that name is the agent's business.
        put("run-6", &agent, serde_json::json!("not a link"));
        // An enterprise host is a web PR link too, and `#<n>` is what the
        // app records for a PR gh gave no URL for.
        put("run-7", &open, serde_json::json!("https://git.example.com/o/r/pull/3"));
        put("run-8", &open, serde_json::json!("#12"));
        put("run-9", &open, serde_json::json!("#-1"));
        let ids: Vec<String> = load_runs(tmp.path()).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1", "run-6", "run-7", "run-8"]);
    }

    #[test]
    fn a_pr_link_has_a_host_owner_name_and_pull_number() {
        for ok in [
            "https://github.com/o/r/pull/7",
            "https://github.com/o/r/pull/7/",
            "http://git.example.com:8443/team-1/my.repo_x/pull/12",
            "#12",
        ] {
            assert!(is_pr_link(ok), "{ok}");
        }
        for bad in [
            "https://github.com/pull/7",
            "https://github.com/o/pull/7",
            "https://github.com/o/r/x/pull/7",
            "https://github.com//r/pull/7",
            "https://github.com/o//pull/7",
            "https://github.com/o/r/pull/7/files",
            "https://github.com/o/r/pull/7?x=1",
            "https://github.com/o/r/pull/7#c",
            "https://github.com/o/r/pull/",
            "https://github.com/o/r/pull/7a",
            "https://github.com/o/r/issues/7",
            "https://github.com/../r/pull/7",
            "https://u@github.com/o/r/pull/7",
            "https:///o/r/pull/7",
            "ftp://github.com/o/r/pull/7",
            "#",
            "#1a",
            "https://-x.example.com/o/r/pull/7",
            "https://.example.com/o/r/pull/7",
            "https://-/o/r/pull/7",
        ] {
            assert!(!is_pr_link(bad), "{bad}");
        }
    }

    #[test]
    fn load_runs_drops_runs_naming_an_agent_that_is_not_a_factory_agent_kind() {
        use crate::run::{AgentSwitch, ParkedOn, StageAttempt};
        let tmp = tempfile::tempdir().unwrap();
        let switched = |from: &str, to: &str| StageAttempt {
            stage: "implement".into(),
            attempt: 1,
            started_at: "2026-01-01".into(),
            finished_at: None,
            inputs: Default::default(),
            result: None,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: vec![],
            review_answers: vec![],
            verified_change: None,
            switch: Some(AgentSwitch { from: from.into(), to: to.into() }),
        };
        let mut n = 0;
        let mut put = |edit: &dyn Fn(&mut Run)| {
            n += 1;
            let mut r = run(&format!("run-{n}"), &format!("2026-01-{n:02}"));
            edit(&mut r);
            save_run(tmp.path(), &r).unwrap();
        };
        // Plain agent kinds: kept.
        put(&|r| r.attempts.push(switched("codex", "claude-code")));
        put(&|r| {
            r.state = RunState::Limited {
                stage: "implement".into(),
                agent: "codex".into(),
                until: "2026-01-02T00:00:00Z".into(),
            }
        });
        // Anything else at a switch, a limit or a park: dropped.
        for bad in ["/bin/sh", "../../x/evil", "C:\\x\\evil.exe", "aider", "other", "", "grok"] {
            put(&|r| r.attempts.push(switched("codex", bad)));
            put(&|r| r.attempts.push(switched(bad, "codex")));
            put(&|r| {
                r.state = RunState::Limited {
                    stage: "implement".into(),
                    agent: bad.into(),
                    until: "2026-01-02T00:00:00Z".into(),
                }
            });
            put(&|r| {
                r.state = RunState::NeedsYou { stage: "implement".into(), question: "q".into() };
                r.parked_on = Some(ParkedOn { cause: "login".into(), agent: bad.into() });
            });
        }
        let ids: Vec<String> = load_runs(tmp.path()).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1", "run-2"]);
    }

    /// [`run_locked_elsewhere`] on a thread: a probe that waits on a pipe
    /// fails the test rather than hanging it.
    #[cfg(unix)]
    fn probe(dir: &Path, id: &str) -> io::Result<bool> {
        let (dir, id) = (dir.to_path_buf(), id.to_string());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(run_locked_elsewhere(&dir, &id)).ok());
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the probe returned")
    }

    #[cfg(unix)]
    #[test]
    fn a_lease_probe_follows_no_link() {
        use std::os::unix::fs::symlink;
        let held_dir = tempfile::tempdir().unwrap();
        let held = lease_run(held_dir.path(), "r1").unwrap().unwrap();
        let held_lock = held_dir.path().join("r1").join("run.lock");
        // A link at the lock file, at the run's folder or at the runs folder,
        // to a lock another holder has: not followed.
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        fs::create_dir_all(runs.join("r1")).unwrap();
        symlink(&held_lock, runs.join("r1").join("run.lock")).unwrap();
        assert!(probe(&runs, "r1").is_err(), "a link at run.lock");
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        fs::create_dir_all(&runs).unwrap();
        symlink(held_dir.path().join("r1"), runs.join("r1")).unwrap();
        assert!(probe(&runs, "r1").is_err(), "a link at the run's folder");
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        symlink(held_dir.path(), &runs).unwrap();
        assert!(probe(&runs, "r1").is_err(), "a link at the runs folder");
        // A second name for the held lock (a hard link): refused.
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("r1")).unwrap();
        fs::hard_link(&held_lock, tmp.path().join("r1").join("run.lock")).unwrap();
        assert!(probe(tmp.path(), "r1").is_err(), "a hard link at run.lock");
        fs::remove_file(tmp.path().join("r1").join("run.lock")).unwrap();
        // A plain run's lease still reads as it is.
        assert!(probe(held_dir.path(), "r1").unwrap());
        drop(held);
        assert!(!probe(held_dir.path(), "r1").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_lease_probe_waits_on_no_pipe() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("r1")).unwrap();
        let fifo = std::ffi::CString::new(tmp.path().join("r1").join("run.lock").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(probe(tmp.path(), "r1").is_err(), "a pipe at run.lock");
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_run_is_seen_without_following_a_link() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        assert!(!run_saved(tmp.path(), "r1").unwrap(), "no runs folder");
        save_run(tmp.path(), &run("r1", "2026-01-01")).unwrap();
        assert!(run_saved(tmp.path(), "r1").unwrap());
        assert!(!run_saved(tmp.path(), "r2").unwrap(), "no run folder");
        fs::create_dir_all(tmp.path().join("r3")).unwrap();
        assert!(!run_saved(tmp.path(), "r3").unwrap(), "no run.json");
        // A dangling link at run.json is something there, not a gone run.
        fs::create_dir_all(tmp.path().join("r4")).unwrap();
        symlink(tmp.path().join("nowhere"), tmp.path().join("r4").join("run.json")).unwrap();
        assert!(run_saved(tmp.path(), "r4").unwrap());
        // A link at the run's folder is an error, not followed.
        symlink(tmp.path().join("r1"), tmp.path().join("r5")).unwrap();
        assert!(run_saved(tmp.path(), "r5").is_err());
    }

    #[test]
    fn stage_dir_is_inside_dot_harness() {
        assert_eq!(
            stage_dir(Path::new("/wt"), "r1", "triage", 1),
            PathBuf::from("/wt/.harness/factory/r1/triage-1")
        );
    }

    #[test]
    fn prepare_stage_dir_clears_a_stale_result() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = stage_dir(tmp.path(), "r1", "triage", 1);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("result.json"), "old").unwrap();
        let (prompt, result) = prepare_stage_dir(tmp.path(), &dir, "do it").unwrap();
        assert_eq!(fs::read_to_string(prompt).unwrap(), "do it");
        assert!(!result.exists());
        assert_eq!(result, dir.join("result.json"));
        prepare_stage_dir(tmp.path(), &dir, "again").unwrap();
    }

    /// A repo can commit `.harness` (or a folder inside it) as a link; the
    /// app's stage prompt is never written through one out of the worktree.
    #[cfg(unix)]
    #[test]
    fn prepare_stage_dir_refuses_links_in_harness() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        for link in [".harness", ".harness/factory", ".harness/factory/r1", ".harness/factory/r1/triage-1"] {
            let wt = tempfile::tempdir().unwrap();
            let at = wt.path().join(link);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            symlink(outside.path(), &at).unwrap();
            let dir = stage_dir(wt.path(), "r1", "triage", 1);
            assert!(prepare_stage_dir(wt.path(), &dir, "do it").is_err(), "{link}");
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0, "{link}");
        }
        // `prompt.md` itself a link out: replaced, never written through.
        let wt = tempfile::tempdir().unwrap();
        let dir = stage_dir(wt.path(), "r1", "triage", 1);
        fs::create_dir_all(&dir).unwrap();
        let target = outside.path().join("victim");
        fs::write(&target, "keep").unwrap();
        symlink(&target, dir.join("prompt.md")).unwrap();
        prepare_stage_dir(wt.path(), &dir, "do it").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(!fs::symlink_metadata(dir.join("prompt.md")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(dir.join("prompt.md")).unwrap(), "do it");
        // `.harness` a file: refused too.
        let wt = tempfile::tempdir().unwrap();
        fs::write(wt.path().join(".harness"), "x").unwrap();
        let dir = stage_dir(wt.path(), "r1", "triage", 1);
        assert!(prepare_stage_dir(wt.path(), &dir, "do it").is_err());
    }

    #[test]
    fn probe_waits_for_a_stable_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("result.json");
        let mut probe = ResultProbe::new();
        assert!(probe.poll(&path).is_none());
        fs::write(&path, r#"{"status": "do"#).unwrap();
        assert!(probe.poll(&path).is_none());
        fs::write(
            &path,
            r#"{"status": "done", "next": "implement", "outputs": {}}"#,
        )
        .unwrap();
        assert!(probe.poll(&path).is_none());
        assert!(matches!(
            probe.poll(&path),
            Some(Ok(StageResult::Done { .. }))
        ));
        // Reset after Some: the same file needs two fresh sightings again.
        assert!(probe.poll(&path).is_none());
    }

    #[test]
    fn probe_ignores_an_empty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("result.json");
        fs::write(&path, "").unwrap();
        let mut probe = ResultProbe::new();
        for _ in 0..3 {
            assert!(probe.poll(&path).is_none());
        }
        fs::write(&path, r#"{"status": "fail", "reason": "r"}"#).unwrap();
        assert!(probe.poll(&path).is_none());
        assert!(matches!(
            probe.poll(&path),
            Some(Ok(StageResult::Fail { .. }))
        ));
    }

    #[test]
    fn probe_reports_invalid_json_once_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("result.json");
        fs::write(&path, "not json").unwrap();
        let mut probe = ResultProbe::new();
        assert!(probe.poll(&path).is_none());
        assert!(matches!(probe.poll(&path), Some(Err(_))));
    }

    #[cfg(unix)]
    #[test]
    fn probe_does_not_follow_a_link_at_the_result() {
        let tmp = tempfile::tempdir().unwrap();
        let elsewhere = tmp.path().join("elsewhere.json");
        fs::write(&elsewhere, r#"{"status":"fail","reason":"x"}"#).unwrap();
        let path = tmp.path().join("result.json");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let mut probe = ResultProbe::new();
        let first = probe.poll(&path);
        let second = probe.poll(&path);
        assert!(
            !matches!(first, Some(Ok(_))) && !matches!(second, Some(Ok(_))),
            "a linked result is not read: {first:?} {second:?}"
        );
    }

    #[test]
    fn probe_refuses_an_oversized_result() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("result.json");
        let mut text = String::from(r#"{"status":"fail","reason":""#);
        text.push_str(&"x".repeat(MAX_RESULT_BYTES as usize));
        text.push_str(r#""}"#);
        fs::write(&path, text).unwrap();
        let mut probe = ResultProbe::new();
        assert!(probe.poll(&path).is_none());
        assert!(matches!(probe.poll(&path), Some(Err(_))));
    }

    #[test]
    fn snapshot_round_trips_and_a_missing_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_blueprint_snapshot(dir.path(), "run-1").unwrap(), None);
        save_blueprint_snapshot(dir.path(), "run-1", &Blueprint::builtin()).unwrap();
        assert_eq!(
            load_blueprint_snapshot(dir.path(), "run-1").unwrap(),
            Some(Blueprint::builtin())
        );
    }

    #[test]
    fn a_snapshot_past_the_size_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("run-1")).unwrap();
        // A snapshot that parses, padded past the cap with a YAML comment.
        let mut yaml = Blueprint::builtin().to_yaml();
        yaml.push_str("\n# ");
        yaml.push_str(&"x".repeat(MAX_SNAPSHOT_BYTES as usize));
        yaml.push('\n');
        fs::write(dir.path().join("run-1/blueprint.yaml"), yaml).unwrap();
        let err = load_blueprint_snapshot(dir.path(), "run-1").unwrap_err();
        assert!(format!("{err}").contains("MB"), "{err}");
    }

    #[test]
    fn a_snapshot_of_a_workflow_at_its_size_limit_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut bp = Blueprint::builtin();
        // Every prompt at its file limit, full of characters YAML escapes,
        // until the workflow holds its whole budget.
        let mut budget = crate::MAX_WORKFLOW_BYTES as usize;
        let unit = "\"q\" \\ \t\u{1}x\n";
        let agents: Vec<String> =
            bp.stages.values().filter(|s| !bp.is_foreman(s)).map(|s| s.name.clone()).collect();
        for name in agents {
            let take = budget.min(crate::MAX_WORKFLOW_FILE_BYTES as usize);
            bp.stages.get_mut(&name).unwrap().prompt = unit.repeat(take / unit.len());
            budget -= take;
        }
        save_blueprint_snapshot(dir.path(), "run-1", &bp).unwrap();
        assert_eq!(load_blueprint_snapshot(dir.path(), "run-1").unwrap(), Some(bp));
    }

    /// Make a FIFO at `path`.
    #[cfg(unix)]
    fn mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    /// Run `f` on a thread and wait at most a few seconds for it, so a read
    /// that blocks fails the test instead of hanging it.
    #[cfg(unix)]
    fn within_seconds<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    /// Open the FIFO for writing (without waiting) so a reader stuck on it
    /// is let go once the test is over.
    #[cfg(unix)]
    fn release(fifo: &Path) {
        use std::os::unix::fs::OpenOptionsExt as _;
        let _ = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo);
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_a_snapshot_or_run_file_is_refused_without_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        save_run(&runs, &run("run-1", "2026-01-01")).unwrap();
        fs::create_dir_all(runs.join("run-2")).unwrap();
        let snapshot = runs.join("run-1").join("blueprint.yaml");
        let run_json = runs.join("run-2").join("run.json");
        mkfifo(&snapshot);
        mkfifo(&run_json);
        let dir = runs.clone();
        let loaded = within_seconds(move || load_blueprint_snapshot(&dir, "run-1").is_err());
        release(&snapshot);
        assert_eq!(loaded, Some(true), "a pipe snapshot is an error, read without waiting");
        let dir = runs.clone();
        let ids = within_seconds(move || load_runs(&dir).into_iter().map(|r| r.id).collect::<Vec<_>>());
        release(&run_json);
        assert_eq!(ids, Some(vec!["run-1".to_string()]));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_a_snapshot_or_run_file_or_run_folder_is_not_followed() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let runs = tmp.path().join("factory");
        // Real runs kept elsewhere, reachable only through links.
        let elsewhere = tmp.path().join("elsewhere");
        save_run(&elsewhere, &run("run-2", "2026-01-02")).unwrap();
        save_run(&elsewhere, &run("run-3", "2026-01-03")).unwrap();
        save_blueprint_snapshot(&elsewhere, "run-1", &Blueprint::builtin()).unwrap();
        save_run(&runs, &run("run-1", "2026-01-01")).unwrap();
        symlink(elsewhere.join("run-1/blueprint.yaml"), runs.join("run-1/blueprint.yaml")).unwrap();
        fs::create_dir_all(runs.join("run-2")).unwrap();
        symlink(elsewhere.join("run-2/run.json"), runs.join("run-2/run.json")).unwrap();
        symlink(elsewhere.join("run-3"), runs.join("run-3")).unwrap();
        assert!(load_blueprint_snapshot(&runs, "run-1").is_err(), "a linked snapshot is an error, not read");
        let ids: Vec<String> = load_runs(&runs).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1"]);
        // A runs folder that is itself a link has no runs.
        let linked = tmp.path().join("linked");
        symlink(&elsewhere, &linked).unwrap();
        assert!(load_runs(&linked).is_empty());
        assert!(load_blueprint_snapshot(&linked, "run-1").is_err());
    }

    #[test]
    fn an_oversized_run_file_is_skipped_and_the_others_still_load() {
        let tmp = tempfile::tempdir().unwrap();
        save_run(tmp.path(), &run("run-1", "2026-01-01")).unwrap();
        save_run(tmp.path(), &run("run-3", "2026-01-03")).unwrap();
        // A run that parses, padded past the cap with whitespace.
        let mut json = serde_json::to_vec(&run("run-2", "2026-01-02")).unwrap();
        json.extend(std::iter::repeat_n(b' ', MAX_RUN_BYTES as usize));
        fs::create_dir_all(tmp.path().join("run-2")).unwrap();
        fs::write(tmp.path().join("run-2/run.json"), json).unwrap();
        let ids: Vec<String> = load_runs(tmp.path()).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["run-1", "run-3"]);
    }

    #[test]
    fn a_broken_snapshot_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("run-1")).unwrap();
        fs::write(dir.path().join("run-1/blueprint.yaml"), "blueprint: [x").unwrap();
        assert!(load_blueprint_snapshot(dir.path(), "run-1").is_err());
    }

    #[test]
    fn an_unreadable_snapshot_is_an_error_not_none() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: a read error that is not NotFound.
        fs::create_dir_all(dir.path().join("run-1/blueprint.yaml")).unwrap();
        assert!(load_blueprint_snapshot(dir.path(), "run-1").is_err());
    }

    #[test]
    fn a_snapshot_with_a_file_prompt_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("run-1")).unwrap();
        let yaml = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: stages/a.md\n      to: end\n";
        fs::write(dir.path().join("run-1/blueprint.yaml"), yaml).unwrap();
        let err = load_blueprint_snapshot(dir.path(), "run-1").unwrap_err();
        assert!(format!("{err:?}").contains("stages/a.md"), "{err:?}");
    }

    #[test]
    fn kept_prompts_sit_next_to_run_json_and_do_not_confuse_load_runs() {
        let dir = tempfile::tempdir().unwrap();
        save_run(dir.path(), &run("run-1", "2026-01-01")).unwrap();
        let path = keep_prompt(dir.path(), "run-1", "triage", 1, "hi").unwrap();
        assert_eq!(path, kept_prompt_path(dir.path(), "run-1", "triage", 1));
        assert_eq!(path, dir.path().join("run-1/triage-1/prompt.md"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "hi");
        let runs = load_runs(dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "run-1");
    }

    #[cfg(unix)]
    #[test]
    fn run_files_are_private_and_never_written_through_a_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        let runs = runs_dir(tmp.path(), "task");
        save_run(&runs, &run("r1", "2026-01-01T00:00:00Z")).unwrap();
        save_blueprint_snapshot(&runs, "r1", &Blueprint::builtin()).unwrap();
        let prompt = keep_prompt(&runs, "r1", "plan", 1, "do it").unwrap();
        let lease = lease_run(&runs, "r1").unwrap();
        assert!(lease.is_some());
        for file in [runs.join("r1").join("run.json"), runs.join("r1").join("blueprint.yaml"), prompt.clone(), runs.join("r1").join("run.lock")] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        for dir in [runs.clone(), runs.join("r1"), prompt.parent().unwrap().to_path_buf()] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }

        // Links in place of a run's folder, a stage folder and the lock.
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, runs.join("r2")).unwrap();
        assert!(save_run(&runs, &run("r2", "2026-01-01T00:00:00Z")).is_err());
        assert!(save_blueprint_snapshot(&runs, "r2", &Blueprint::builtin()).is_err());
        assert!(lease_run(&runs, "r2").is_err());
        symlink(&elsewhere, runs.join("r1").join("build-1")).unwrap();
        assert!(keep_prompt(&runs, "r1", "build", 1, "x").is_err());
        let outside = tmp.path().join("outside.lock");
        fs::create_dir_all(runs.join("r3")).unwrap();
        symlink(&outside, runs.join("r3").join("run.lock")).unwrap();
        assert!(lease_run(&runs, "r3").is_err());
        assert!(!outside.exists(), "a lock made through a link");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn stage_files_are_private_and_never_written_through_a_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        let dir = stage_dir(&wt, "r1", "plan", 1);
        write_stage_file(&dir.join("answer.md"), b"yes").unwrap();
        let mode = fs::metadata(dir.join("answer.md")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let other = tmp.path().join("other");
        fs::create_dir_all(other.join(".harness")).unwrap();
        symlink(&elsewhere, other.join(".harness").join("factory")).unwrap();
        let linked = stage_dir(&other, "r1", "plan", 1).join("correction.md");
        assert!(write_stage_file(&linked, b"x").is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}
