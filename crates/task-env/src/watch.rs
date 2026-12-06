//! Watching `<data_dir>/environments/` for report, exit and pid files.
//!
//! The directory is watched (not each file), recursively, so files written
//! by rename are seen, as in `status-watch`. Only the files that change a
//! state count: the report, the exit status and the runner's pid. Logs (a
//! busy server writes its start log all the time) and the app's own store
//! saves do not.

use std::path::Path;
use std::sync::mpsc::{channel, Receiver};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

/// Whether a change to `path` can change an environment's state.
fn counts(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| matches!(n, "report" | "exit" | "runner.pid"))
}

/// A live watch; something changed when [`Self::changed`] says so.
pub struct EnvWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<()>,
}

impl EnvWatcher {
    /// Watch `root` (created if missing).
    pub fn new(root: &Path) -> notify::Result<Self> {
        os_compat::private_fs::create_private_dirs(root).map_err(notify::Error::io)?;
        let (tx, rx) = channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if res.is_ok_and(|e| !e.kind.is_access() && e.paths.iter().any(|p| counts(p))) {
                let _ = tx.send(());
            }
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(EnvWatcher {
            _watcher: watcher,
            rx,
        })
    }

    /// Whether anything changed since the last call (drains the events).
    pub fn changed(&self) -> bool {
        let mut any = false;
        while self.rx.try_recv().is_ok() {
            any = true;
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn only_state_files_count() {
        assert!(counts(Path::new("/d/environments/e/report")));
        assert!(counts(Path::new("/d/environments/e/exit")));
        assert!(counts(Path::new("/d/environments/e/runner.pid")));
        assert!(!counts(Path::new("/d/environments/e/start.log")));
        assert!(!counts(Path::new("/d/environments/environments.json")));
        assert!(!counts(Path::new("/d/environments/e/exit.tmp")));
    }

    #[test]
    fn a_report_write_is_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("environments");
        // The folder first: inotify watches a new subfolder only once it
        // has seen it created, so a write right after could be missed.
        std::fs::create_dir_all(root.join("e")).unwrap();
        let w = EnvWatcher::new(&root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut n = 0;
        loop {
            n += 1;
            std::fs::write(root.join("e").join("report"), format!("url=x{n}\n")).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            if w.changed() {
                break;
            }
            assert!(Instant::now() < deadline, "no event");
        }
    }
}
