//! Run a child process headlessly with a cancel flag, a deadline and bounded
//! output. Shared by the review overview and the workflow chat.

use std::io::{self, Read, Seek, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub(crate) struct RunControl {
    pub(crate) cancelled: Arc<AtomicBool>,
    pub(crate) deadline: Instant,
    /// The error text when `cancelled` is set.
    pub(crate) cancelled_text: &'static str,
}

impl RunControl {
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(self.cancelled_text.to_string());
        }
        if Instant::now() >= self.deadline {
            return Err("The operation timed out.".to_string());
        }
        Ok(())
    }

    pub(crate) fn capture(
        &self,
        command: &mut Command,
        input: Option<&[u8]>,
        limit: usize,
    ) -> Result<Capture, String> {
        self.check()?;
        let program = command.get_program().to_string_lossy().into_owned();
        self.capture_process(command, input, limit)
            .map_err(|err| format!("{program}: {err}"))?
    }

    fn capture_process(
        &self,
        command: &mut Command,
        input: Option<&[u8]>,
        limit: usize,
    ) -> io::Result<Result<Capture, String>> {
        // Stdin is a file we already sized. Stdout and stderr are pipes drained
        // while the child runs: a temp file would grow without a limit until
        // the child exited, and a pipe we stopped reading would stall it.
        let stdin = match input {
            Some(input) => {
                let mut file = tempfile::tempfile()?;
                file.write_all(input)?;
                file.rewind()?;
                Stdio::from(file)
            }
            None => Stdio::null(),
        };
        command
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing stderr"))?;
        let stdout_thread = std::thread::spawn(move || drain_bounded(stdout, limit));
        let stderr_thread = std::thread::spawn(move || drain_bounded(stderr, 2048));
        // The child is not reaped until its tree is dealt with below: until
        // then its PID (and on Unix the process group it leads) can't be
        // given to another process, so `kill_tree` never reaches one that
        // is not ours.
        let status = loop {
            match has_exited(&mut child) {
                Ok(true) => break Ok(Ok(())),
                Ok(false) => {}
                Err(err) => {
                    stop_child(&mut child);
                    break Err(err);
                }
            }
            if let Err(message) = self.check() {
                stop_child(&mut child);
                break Ok(Err(message));
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        // On an error, a timeout or Stop the readers are not joined: a
        // process that left the child's group can still hold the pipes, and
        // the readers end on their own when it lets go.
        match status {
            Err(err) => return Err(err),
            Ok(Err(message)) => return Ok(Err(message)),
            Ok(Ok(())) => {}
        }
        // The child has exited, but a process it started can still hold its
        // pipes: the deadline and Stop still apply while the readers finish.
        // `child` is not reaped yet (Unix) and its handle is still open
        // (Windows), so `child.id()` is still this child's.
        while !(stdout_thread.is_finished() && stderr_thread.is_finished()) {
            if let Err(message) = self.check() {
                os_compat::process::kill_tree(child.id());
                let _ = child.wait();
                return Ok(Err(message));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let status = child.wait()?;
        let (bytes, truncated) = stdout_thread.join().unwrap_or((Vec::new(), false));
        let (stderr, _) = stderr_thread.join().unwrap_or((Vec::new(), false));
        Ok(Ok(Capture {
            status,
            bytes,
            stderr,
            truncated,
        }))
    }
}

/// Read `reader` to EOF, keeping at most `limit` bytes. The rest is discarded
/// so the writer's pipe does not fill.
fn drain_bounded(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let room = limit.saturating_sub(kept.len());
        if n > room {
            truncated = true;
        }
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    (kept, truncated)
}

/// Whether `child` has exited, without reaping it: the zombie keeps its
/// PID and the process group it leads reserved until `child.wait()`.
#[cfg(unix)]
fn has_exited(child: &mut std::process::Child) -> io::Result<bool> {
    // SAFETY: `siginfo_t` is plain data, valid zeroed; `waitid` writes it
    // for our own child's PID and does not reap it (`WNOWAIT`).
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let pid = child.id() as libc::id_t;
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    if unsafe { libc::waitid(libc::P_PID, pid, &mut info, flags) } == -1 {
        let err = io::Error::last_os_error();
        return match err.kind() {
            io::ErrorKind::Interrupted => Ok(false),
            _ => Err(err),
        };
    }
    // With `WNOHANG`, a child that has not exited leaves `si_pid` zero.
    // SAFETY: `waitid` succeeded, so `info` is initialised.
    Ok(unsafe { info.si_pid() } != 0)
}

/// Whether `child` has exited. Windows gives a PID back only once every
/// handle to the process is closed, and `child` keeps one open until it is
/// dropped, after `kill_tree` has run on its tree.
#[cfg(windows)]
fn has_exited(child: &mut std::process::Child) -> io::Result<bool> {
    Ok(child.try_wait()?.is_some())
}

fn stop_child(child: &mut std::process::Child) {
    // Its whole tree, while the child is still there to find it by: on Unix
    // the process group it leads, on Windows (`taskkill /T`) what a `.cmd`
    // launcher started, which holds the output pipes the readers wait on.
    os_compat::process::kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) struct Capture {
    pub(crate) status: ExitStatus,
    pub(crate) bytes: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) truncated: bool,
}

impl Capture {
    pub(crate) fn checked(self, operation: &str, reject_truncated: bool) -> Result<Self, String> {
        if !self.status.success() {
            let stderr = String::from_utf8_lossy(&self.stderr);
            let detail = stderr.trim();
            if !detail.is_empty() {
                return Err(format!("{operation} failed. {detail}"));
            }
            // Some CLIs (notably `claude --print`) write usage, auth, and
            // option errors to stdout while leaving stderr empty.
            let stdout = String::from_utf8_lossy(&self.bytes);
            let detail = stdout.trim();
            if !detail.is_empty() {
                let snippet: String = detail.chars().take(600).collect();
                let suffix = if detail.chars().count() > 600 { "…" } else { "" };
                return Err(format!("{operation} failed. {snippet}{suffix}"));
            }
            return Err(format!("{operation} failed ({}).", self.status));
        }
        if reject_truncated && self.truncated {
            return Err(format!("{operation} exceeded the output limit."));
        }
        Ok(self)
    }

    pub(crate) fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn an_exited_child_is_seen_but_not_reaped_until_waited() {
        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !has_exited(&mut child).unwrap() {
            assert!(Instant::now() < deadline, "the child never exited");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Still there as a zombie: its PID is not free for another process.
        assert!(has_exited(&mut child).unwrap());
        // SAFETY: signal 0 only checks the PID exists.
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, 0) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(3));
    }

    #[test]
    fn capture_keeps_a_bounded_prefix_while_the_child_is_still_writing() {
        let mut command = Command::new("sh");
        command.args(["-c", "dd if=/dev/zero bs=1024 count=256 2>/dev/null"]);
        let run = RunControl {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled_text: "Cancelled.",
        };
        let capture = run.capture(&mut command, None, 100).unwrap();
        assert!(capture.truncated);
        assert_eq!(capture.bytes.len(), 100);
        assert!(capture.status.success());
    }

    #[cfg(unix)]
    #[test]
    fn capture_ends_at_the_deadline_when_a_descendant_keeps_the_pipe() {
        // The descendant stays in the child's group, saying its pid in a
        // file: the timeout must not wait for the readers, and must kill it.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > '{}'; echo hi", pid_file.display());
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        let run = RunControl {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_millis(500),
            cancelled_text: "Cancelled.",
        };
        let started = Instant::now();
        let result = run.capture(&mut command, None, 100);
        let elapsed = started.elapsed();
        let sleeper: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let wait = Instant::now();
        while os_compat::process::is_alive(sleeper) && wait.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let survived = os_compat::process::is_alive(sleeper);
        if survived {
            // Not left running past a failed test.
            os_compat::process::kill_tree(sleeper);
        }
        assert_eq!(result.err().as_deref(), Some("The operation timed out."));
        assert!(elapsed < Duration::from_secs(3));
        assert!(!survived, "the in-group descendant outlived the timeout");
    }
    /// A process that left the child's group keeps the pipes after the
    /// group is killed: a timeout must not wait for the readers.
    #[cfg(unix)]
    #[test]
    fn capture_ends_at_the_deadline_when_a_process_leaves_the_group() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "perl -e 'use POSIX; setsid(); sleep 30' & sleep 30",
        ]);
        let run = RunControl {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_millis(500),
            cancelled_text: "Cancelled.",
        };
        let started = Instant::now();
        let result = run.capture(&mut command, None, 100);
        assert_eq!(result.err().as_deref(), Some("The operation timed out."));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn checked_falls_back_to_stdout_when_stderr_is_empty() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'monthly spend limit reached\\n'; exit 1"]);
        let run = RunControl {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled_text: "Cancelled.",
        };
        let err = run
            .capture(&mut command, None, 1024)
            .unwrap()
            .checked("Claude Code chat", true)
            .err()
            .unwrap();
        assert_eq!(err, "Claude Code chat failed. monthly spend limit reached");
    }
}
