//! Disk layout for runs and stage folders, and probing a stage's result file.
//!
//! No clock and no randomness: ordering comes from `Run::created_at`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tempfile::NamedTempFile;

use crate::blueprint::{Blueprint, BlueprintError};
use crate::result::{parse_result, StageResult};
use crate::run::Run;

/// `<tasks_root>/<slug>/factory`.
pub fn runs_dir(tasks_root: &Path, task_slug: &str) -> PathBuf {
    tasks_root.join(task_slug).join("factory")
}

/// Atomically write `<runs_dir>/<run.id>/run.json`.
pub fn save_run(runs_dir: &Path, run: &Run) -> io::Result<()> {
    let dir = runs_dir.join(&run.id);
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_vec_pretty(run).map_err(io::Error::other)?;
    let mut tmp = NamedTempFile::new_in(&dir)?;
    tmp.write_all(&json)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("run.json")).map_err(|e| e.error)?;
    Ok(())
}

/// Atomically write the run's own complete blueprint to
/// `<runs_dir>/<run_id>/blueprint.yaml`.
pub fn save_blueprint_snapshot(runs_dir: &Path, run_id: &str, bp: &Blueprint) -> io::Result<()> {
    let dir = runs_dir.join(run_id);
    fs::create_dir_all(&dir)?;
    let mut tmp = NamedTempFile::new_in(&dir)?;
    tmp.write_all(bp.to_yaml().as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("blueprint.yaml"))
        .map_err(|e| e.error)?;
    Ok(())
}

/// The run's blueprint snapshot. `Ok(None)` when there is none; any other
/// read problem, or a snapshot that does not parse (including one that
/// points at a `file:` prompt, since a snapshot is self-contained), is an error.
pub fn load_blueprint_snapshot(
    runs_dir: &Path,
    run_id: &str,
) -> Result<Option<Blueprint>, BlueprintError> {
    let text = match fs::read_to_string(runs_dir.join(run_id).join("blueprint.yaml")) {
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, prompt)?;
    Ok(path)
}

/// This process's lease on run `run_id`: an exclusive lock on
/// `<runs_dir>/<run_id>/run.lock`, held while the returned file stays
/// open. `Ok(None)` when another holder (another app instance) has it.
/// `run.json` itself is replaced on every save, so it cannot carry a lock.
pub fn lease_run(runs_dir: &Path, run_id: &str) -> io::Result<Option<fs::File>> {
    let dir = runs_dir.join(run_id);
    fs::create_dir_all(&dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("run.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Whether another holder has the lease on run `run_id`, probed by taking
/// the lock and letting it go at once. `false` when the run has no lock
/// file (it was never leased). A lease this process holds through
/// [`lease_run`] also reads as `true`, so ask only about runs it does not
/// hold.
pub fn run_locked_elsewhere(runs_dir: &Path, run_id: &str) -> io::Result<bool> {
    let file = match fs::OpenOptions::new()
        .write(true)
        .open(runs_dir.join(run_id).join("run.lock"))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        // Dropping the file releases the lock.
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Every readable run under `runs_dir`, oldest first. Unreadable or
/// unparsable entries are skipped.
pub fn load_runs(runs_dir: &Path) -> Vec<Run> {
    let Ok(entries) = fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    let mut runs: Vec<Run> = entries
        .flatten()
        .filter_map(|e| fs::read(e.path().join("run.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Run>(&bytes).ok())
        .collect();
    runs.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    runs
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
    fs::create_dir_all(dir)?;
    let prompt_path = dir.join("prompt.md");
    let result_path = dir.join("result.json");
    fs::write(&prompt_path, prompt)?;
    match fs::remove_file(&result_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok((prompt_path, result_path))
}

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
        let Some(meta) = fs::metadata(result_path).ok().filter(|m| m.len() > 0) else {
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
        Some(match fs::read_to_string(result_path) {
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
}
