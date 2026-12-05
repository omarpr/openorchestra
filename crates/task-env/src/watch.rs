//! Watching `<data_dir>/environments/` for report, exit and pid files.
//!
//! The directory is watched (not each file), recursively, so files written
//! by rename are seen, as in `status-watch`.

use std::path::Path;
use std::sync::mpsc::{channel, Receiver};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

/// A live watch; something changed when [`Self::changed`] says so.
pub struct EnvWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<()>,
}

impl EnvWatcher {
    /// Watch `root` (created if missing).
    pub fn new(root: &Path) -> notify::Result<Self> {
        std::fs::create_dir_all(root).map_err(notify::Error::io)?;
        let (tx, rx) = channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if res.is_ok_and(|e| !e.kind.is_access()) {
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
    fn a_report_write_is_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("environments");
        let w = EnvWatcher::new(&root).unwrap();
        std::fs::create_dir_all(root.join("e")).unwrap();
        std::fs::write(root.join("e").join("report"), "url=x\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !w.changed() {
            assert!(Instant::now() < deadline, "no event");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
