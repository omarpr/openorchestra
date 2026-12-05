//! One environment's gate: Start (while it sets up its tab) and Stop hold
//! it, so they never overlap.
//!
//! A Start takes it on the UI thread and its background half lets go when
//! the runner's session exists (or the launch failed). A stop waits for it
//! off the UI thread, so a Stop pressed while Start is still setting up runs
//! only once the stop copy and the session are there to stop.
//!
//! The Dev and release apps share the environments, so a [`Gate::shared`]
//! gate is also a file lock, `environments/.gates/<name>.lock`: a Start in
//! one instance and a Stop in the other are kept apart too. The lock files
//! live outside the environment's folder (which is removed with it) and are
//! never deleted, so two instances always lock the same file.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
struct Inner {
    held: Mutex<bool>,
    freed: Condvar,
    /// The lock file other instances take too; none for an in-process gate.
    lock: Option<PathBuf>,
}

/// A per-environment gate. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Gate(Arc<Inner>);

/// Held until dropped (on any thread).
#[derive(Debug)]
pub struct GateHold {
    gate: Gate,
    _file: Option<File>,
}

/// `<data_dir>/environments/.gates/<name>.lock`.
pub fn gate_path(data_dir: &Path, name: &str) -> PathBuf {
    crate::env_root(data_dir).join(".gates").join(format!("{name}.lock"))
}

impl Gate {
    /// A gate for this process only.
    pub fn new() -> Self {
        Self::default()
    }

    /// `name`'s gate, shared with every instance using `data_dir`.
    pub fn shared(data_dir: &Path, name: &str) -> Self {
        Gate(Arc::new(Inner {
            lock: Some(gate_path(data_dir, name)),
            ..Inner::default()
        }))
    }

    /// Whether a Start or a stop in this instance holds it now.
    pub fn is_held(&self) -> bool {
        *self.0.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The lock file, locked: `Ok(None)` when another instance holds it.
    fn lock_file(&self) -> std::io::Result<Option<File>> {
        let Some(path) = &self.0.lock else {
            return Ok(None);
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Take it in this process and in the others, or let go of this
    /// process's hold again and say why not.
    fn take(&self) -> Result<GateHold, bool> {
        // `held` is set: this process holds it for now.
        let release = || {
            *self.0.held.lock().unwrap_or_else(|e| e.into_inner()) = false;
            self.0.freed.notify_all();
        };
        if self.0.lock.is_none() {
            return Ok(GateHold { gate: self.clone(), _file: None });
        }
        match self.lock_file() {
            Ok(Some(file)) => Ok(GateHold { gate: self.clone(), _file: Some(file) }),
            // Another instance holds it: worth waiting for.
            Ok(None) => {
                release();
                Err(true)
            }
            // The lock cannot be taken at all: fail closed.
            Err(_) => {
                release();
                Err(false)
            }
        }
    }

    /// Hold it now, or `None` when it is held (here or in another
    /// instance).
    pub fn try_hold(&self) -> Option<GateHold> {
        {
            let mut held = self.0.held.lock().unwrap_or_else(|e| e.into_inner());
            if *held {
                return None;
            }
            *held = true;
        }
        self.take().ok()
    }

    /// Wait at most `timeout` for it, then hold it. Blocking: off the UI
    /// thread only.
    pub fn hold(&self, timeout: Duration) -> Option<GateHold> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let mut held = self.0.held.lock().unwrap_or_else(|e| e.into_inner());
                while *held {
                    let left = deadline.checked_duration_since(Instant::now())?;
                    held = self.0.freed.wait_timeout(held, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                *held = true;
            }
            match self.take() {
                Ok(hold) => return Some(hold),
                Err(false) => return None,
                Err(true) => {
                    let left = deadline.checked_duration_since(Instant::now())?;
                    std::thread::sleep(left.min(Duration::from_millis(50)));
                }
            }
        }
    }
}

impl Drop for GateHold {
    fn drop(&mut self) {
        // The file lock goes with `_file`, after this.
        *self.gate.0.held.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.gate.0.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_held_gate_refuses_another_hold() {
        let gate = Gate::new();
        let h = gate.try_hold().unwrap();
        assert!(gate.is_held());
        assert!(gate.try_hold().is_none());
        assert!(gate.hold(Duration::from_millis(20)).is_none(), "times out");
        drop(h);
        assert!(!gate.is_held());
        assert!(gate.try_hold().is_some());
    }

    #[test]
    fn a_stop_waits_for_a_paused_launch() {
        let gate = Gate::new();
        // The UI thread takes it for a Start; the launch is paused.
        let launch = gate.try_hold().unwrap();
        let session_made = Arc::new(AtomicBool::new(false));
        let stop = {
            let gate = gate.clone();
            let session_made = session_made.clone();
            std::thread::spawn(move || {
                let _h = gate.hold(Duration::from_secs(10)).unwrap();
                // Runs only after the launch made its session.
                session_made.load(Ordering::SeqCst)
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        session_made.store(true, Ordering::SeqCst);
        // The launch's background half lets go on another thread.
        std::thread::spawn(move || drop(launch)).join().unwrap();
        assert!(stop.join().unwrap(), "the stop ran after the launch ended");
    }

    #[test]
    fn two_instances_never_hold_one_environment_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        // Dev and release: each its own gate for the same name.
        let dev = Gate::shared(tmp.path(), "oo-t-web");
        let release = Gate::shared(tmp.path(), "oo-t-web");
        let start = dev.try_hold().unwrap();
        assert!(release.try_hold().is_none(), "the other instance's Start holds it");
        assert!(!release.is_held(), "a refused hold leaves nothing held");
        assert!(release.hold(Duration::from_millis(100)).is_none());
        // A stop in the other instance waits for the Start to let go.
        let stop = {
            let release = release.clone();
            std::thread::spawn(move || release.hold(Duration::from_secs(10)).is_some())
        };
        std::thread::sleep(Duration::from_millis(150));
        drop(start);
        assert!(stop.join().unwrap());
        // Another name is not held.
        assert!(Gate::shared(tmp.path(), "oo-t-api").try_hold().is_some());
    }
}
