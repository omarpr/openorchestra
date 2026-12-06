//! Command execution behind a trait so tests can inject recorded git output
//! (mirrors the `forge` crate's runner — same shape, so a future refactor can
//! hoist it into a shared crate).

use std::io;
use std::path::Path;

/// Captured output of a finished command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Process exit code; `None` if terminated by a signal.
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

/// Runs a command and captures its output. [`SystemRunner`] is the real
/// implementation; tests substitute a scripted fake.
///
/// An `Err` means the command could not be *started* (e.g. `git` missing); a
/// command that started but exited non-zero is an `Ok` with its status, so
/// callers can inspect stderr (git uses exit codes + stderr as signal).
pub trait CommandRunner: Send + Sync {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> io::Result<CommandOutput>;

    /// [`run`](Self::run) with stdout kept as raw bytes, for output that is
    /// not text (a binary file's contents). The default goes through `run`,
    /// whose stdout is already text, which is what a scripted runner holds;
    /// [`SystemRunner`] reads the bytes as they are.
    fn run_bytes(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> io::Result<BytesOutput> {
        let out = self.run(cwd, program, args)?;
        Ok(BytesOutput {
            status: out.status,
            stdout: out.stdout.into_bytes(),
        })
    }
}

/// Output of [`CommandRunner::run_bytes`]: the exit code and stdout as bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytesOutput {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
}

impl BytesOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

/// Executes commands via `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> io::Result<CommandOutput> {
        let mut cmd = os_compat::process::command(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output()?;
        Ok(CommandOutput {
            status: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn run_bytes(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> io::Result<BytesOutput> {
        let mut cmd = os_compat::process::command(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output()?;
        Ok(BytesOutput {
            status: out.status.code(),
            stdout: out.stdout,
        })
    }
}
