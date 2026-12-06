//! Running an environment's stop copy.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::files::{tail_lines, EnvFiles};
use crate::shell_quote;

/// How long a stop may run before it counts as failed.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(120);

/// Run the environment's stop copy, blocking (run it off the UI thread).
///
/// `launcher` turns a shell line into `(program, args)`: the app passes
/// `worktrees::interactive_login_command`, so stop gets the user's login
/// shell as setup does. `cwd` is the worktree when it still exists, else the
/// environment's folder. `env` is what start got. Output goes to `stop.log`.
///
/// `has_copy` is the record's `has_stop_copy`: a copy was taken at Start.
///
/// `Ok` when it exited 0, or when the record was started without a stop
/// script. A copy the record expects but that is missing or unreadable is
/// a failed stop, so the record stays open. Otherwise the error, with the
/// log's last lines; after `timeout` the stop is killed.
pub fn run_stop(
    files: &EnvFiles,
    has_copy: bool,
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
    launcher: impl Fn(&str) -> (String, Vec<String>),
) -> Result<(), String> {
    let script = files.stop_script();
    if !has_copy {
        return Ok(());
    }
    if let Err(e) = fs::File::open(&script) {
        return Err(format!("the stop copy {} could not be read: {e}", script.display()));
    }
    let cwd = if cwd.is_dir() { cwd } else { files.dir.as_path() };
    let log = os_compat::private_fs::remove_if_present(&files.stop_log())
        .and_then(|()| os_compat::private_fs::create_new(&files.stop_log(), 0o600))
        .map_err(|e| format!("stop log: {e}"))?;
    let log2 = log.try_clone().map_err(|e| format!("stop log: {e}"))?;
    let (program, args) = launcher(&shell_quote(&script.to_string_lossy()));
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log2);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group, so a timeout ends the script's children too.
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("stop could not run: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("stop: {e}")),
        }
    };
    let tail = || tail_lines(&files.stop_log(), 20);
    match status {
        Some(s) if s.success() => Ok(()),
        Some(s) => Err(match s.code() {
            Some(code) => format!("stop exited with status {code}\n{}", tail()),
            None => format!("stop was killed\n{}", tail()),
        }),
        None => {
            kill_group(&mut child);
            Err(format!("stop timed out after {} s\n{}", timeout.as_secs(), tail()))
        }
    }
}

fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(line: &str) -> (String, Vec<String>) {
        ("sh".into(), vec!["-c".into(), line.into()])
    }

    fn with_stop(body: &str) -> (tempfile::TempDir, EnvFiles) {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        let src = crate::Script { file_name: "stop.sh".into(), bytes: body.as_bytes().to_vec() };
        crate::copy_stop_script(&[src], &files).unwrap();
        (tmp, files)
    }

    #[test]
    fn a_passing_stop_is_ok_and_gets_the_values() {
        let (tmp, files) = with_stop("#!/bin/sh\necho \"stopping $HARNESS_ENV_NAME in $(pwd)\"\n");
        let env = vec![("HARNESS_ENV_NAME".to_string(), "oo-x".to_string())];
        run_stop(&files, true, tmp.path(), &env, STOP_TIMEOUT, sh).unwrap();
        let log = fs::read_to_string(files.stop_log()).unwrap();
        assert!(log.contains("stopping oo-x in"), "{log}");
    }

    #[test]
    fn a_failing_stop_returns_its_output() {
        let (tmp, files) = with_stop("#!/bin/sh\necho 'vm-1 still there' >&2\nexit 4\n");
        let err = run_stop(&files, true, tmp.path(), &[], STOP_TIMEOUT, sh).unwrap_err();
        assert!(err.starts_with("stop exited with status 4"), "{err}");
        assert!(err.contains("vm-1 still there"), "{err}");
    }

    #[test]
    fn a_record_started_without_a_stop_script_stops_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        assert!(run_stop(&files, false, tmp.path(), &[], STOP_TIMEOUT, sh).is_ok());
    }

    #[test]
    fn a_lost_stop_copy_is_a_failed_stop() {
        let (tmp, files) = with_stop("#!/bin/sh\n");
        fs::remove_file(files.stop_script()).unwrap();
        let err = run_stop(&files, true, tmp.path(), &[], STOP_TIMEOUT, sh).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
    }

    #[test]
    fn a_gone_worktree_runs_stop_in_the_environment_folder() {
        let (tmp, files) = with_stop("#!/bin/sh\npwd\n");
        run_stop(&files, true, &tmp.path().join("gone"), &[], STOP_TIMEOUT, sh).unwrap();
        let log = fs::read_to_string(files.stop_log()).unwrap();
        assert!(log.trim().ends_with("/environments/e"), "{log}");
    }

    #[test]
    fn a_slow_stop_times_out() {
        let (tmp, files) = with_stop("#!/bin/sh\nsleep 30\n");
        let started = Instant::now();
        let err = run_stop(&files, true, tmp.path(), &[], Duration::from_millis(300), sh).unwrap_err();
        assert!(err.starts_with("stop timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
