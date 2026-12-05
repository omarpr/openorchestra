//! One environment's gate: Start (while it sets up its tab) and Stop hold
//! it, so they never overlap.
//!
//! A Start takes it on the UI thread and its background half lets go when
//! the runner's session exists (or the launch failed). A stop waits for it
//! off the UI thread, so a Stop pressed while Start is still setting up runs
//! only once the stop copy and the session are there to stop.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A per-environment gate. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

/// Held until dropped (on any thread).
#[derive(Debug)]
pub struct GateHold(Gate);

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a Start or a stop holds it now.
    pub fn is_held(&self) -> bool {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hold it now, or `None` when it is held.
    pub fn try_hold(&self) -> Option<GateHold> {
        let mut held = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        if *held {
            return None;
        }
        *held = true;
        Some(GateHold(self.clone()))
    }

    /// Wait at most `timeout` for it, then hold it. Blocking: off the UI
    /// thread only.
    pub fn hold(&self, timeout: Duration) -> Option<GateHold> {
        let deadline = Instant::now() + timeout;
        let (lock, freed) = &*self.0;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *held {
            let left = deadline.checked_duration_since(Instant::now())?;
            held = freed.wait_timeout(held, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        *held = true;
        Some(GateHold(self.clone()))
    }
}

impl Drop for GateHold {
    fn drop(&mut self) {
        let (lock, freed) = &*self.0 .0;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = false;
        freed.notify_all();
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
}
