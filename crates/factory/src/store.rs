//! Disk layout for runs and stage folders, and probing a stage's result file.
//!
//! No clock and no randomness: ordering comes from `Run::created_at`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tempfile::NamedTempFile;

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

/// Create the stage folder, write `prompt.md`, drop any stale `result.json`.
/// Returns `(prompt_path, result_path)`.
pub fn prepare_stage_dir(dir: &Path, prompt: &str) -> io::Result<(PathBuf, PathBuf)> {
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
        let (prompt, result) = prepare_stage_dir(&dir, "do it").unwrap();
        assert_eq!(fs::read_to_string(prompt).unwrap(), "do it");
        assert!(!result.exists());
        assert_eq!(result, dir.join("result.json"));
        prepare_stage_dir(&dir, "again").unwrap();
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
}
