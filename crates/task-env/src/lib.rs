//! task-env: the contract between the app and a project's start and stop
//! scripts (task environments, milestone 1).
//!
//! A task can have an **environment**: a running copy of a member project,
//! started by that project's start script in the foreground of a tab on the
//! task. The app keeps an [`EnvRecord`] for it that outlives the script, and
//! stopping runs the copy of the stop script taken at start.
//!
//! Everything here is headless: no GPUI and no tmux. The app owns the tab;
//! this crate owns the names, ports, report file, state rule, record store,
//! settings, the start runner's body and running the stop copy.

pub mod autostart;
pub mod files;
pub mod gate;
pub mod name;
pub mod ports;
pub mod record;
pub mod report;
pub mod runner;
pub mod settings;
pub mod state;
pub mod stop;
pub mod watch;

pub use autostart::{autostart_decision, parse_setup_exit, AutoStart, SetupOutcome};
pub use files::{
    copy_start_scripts, copy_stop_script, env_root, stage_stop_script, tail_lines, EnvFiles, Script,
};
pub use gate::{gate_path, Gate, GateHold};
pub use name::{env_name, valid_name};
pub use ports::{release, reserve, PORT_RANGE};
pub use record::{Ending, EnvRecord, EnvStore, Outcome};
pub use report::{carry_over, parse, Report};
pub use runner::{env_vars, format_runner, pid_alive, write_runner};
pub use settings::EnvSettings;
pub use state::{mark, state, worst, EnvState, Mark, StateInput};
pub use stop::{run_stop, STOP_TIMEOUT};
pub use watch::EnvWatcher;

/// Single-quote `s` for POSIX `sh`.
pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Write `bytes` to `path` whole or not at all (temp file plus rename).
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// How long [`lock`] waits for another instance before giving up.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Hold `<data_dir>/environments/.lock` until the returned file drops: the
/// Dev and release apps share the store and settings, so each change is
/// read, changed and written under it. The lock file itself is never
/// renamed over (a lock on a file an atomic save replaces would be lost).
/// Waits a bounded time, since it is taken on the UI thread.
pub(crate) fn lock(data_dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    let root = files::env_root(data_dir);
    std::fs::create_dir_all(&root)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))?;
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "the environments store is busy in another instance",
                ))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}
