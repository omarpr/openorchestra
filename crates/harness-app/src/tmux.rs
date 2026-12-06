//! tmux integration: pure builders for the client invocation and session
//! classification (this file), plus thin process wrappers (see `runtime`
//! submodule / Task 2). Kept pure so the argv, quoting, and reattach logic are
//! unit-testable without a tmux server or a GUI.

use std::path::Path;

use agent_runtime::{AgentCommand, AgentKind};
use worktrees::{LaunchLine, LoginShell, ShellFamily};

/// The `harness_<slug>_` stem every session for a given key shares. The
/// resource monitor keys off this to attribute a live session back to its
/// worktree, so the slugging lives here and `session_name` builds on it — the
/// two can never drift.
pub fn session_prefix(worktree_key: &str) -> String {
    let mut slug = String::with_capacity(worktree_key.len());
    for ch in worktree_key.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
        } else {
            slug.push('-');
        }
    }
    format!("harness_{slug}_")
}

/// Deterministic tmux session name for a tab. Prefixed so it never collides
/// with the user's own sessions; sanitized to tmux-legal characters.
pub fn session_name(worktree_key: &str, tab_id: u64) -> String {
    format!("{}{tab_id}", session_prefix(worktree_key))
}

/// Single-quote a string for POSIX `sh`, escaping embedded single quotes.
///
/// For lines a POSIX shell runs (`sh <runner>`, adb's remote shell). An agent's
/// launch line is run by the user's login shell, which may not be POSIX: it
/// goes through [`agent_command_line`] instead.
pub fn shell_quote(s: &str) -> String {
    worktrees::posix_quote(s)
}

/// Longest a text gets once quoted for any login shell's launch line, for
/// the caps that decide whether a brief or a prompt rides on it whole.
pub fn launch_quoted_len(s: &str) -> usize {
    worktrees::posix_quote(s)
        .len()
        .max(worktrees::fish_quote(s).len())
}

/// The line the pane's login shell runs for `cmd` (inline env, then the
/// agent's argv), quoted for that shell's `family`, plus the variables it
/// reads (`HARNESS_ARG_<n>`, only for a shell whose quoting the app does
/// not know). See [`worktrees::launch_line`].
///
/// Env goes on as a command prefix (`K=v prog args`) rather than a preceding
/// `export`, so these values win over anything the user's `.zshrc` sets for the
/// agent process without leaking into the shell left behind afterwards.
pub fn agent_command_line(cmd: &AgentCommand, family: ShellFamily) -> LaunchLine {
    worktrees::launch_line(
        family,
        &cmd.program.to_string_lossy(),
        &cmd.args,
        &cmd.env,
    )
}

/// [`agent_command_line`] plus the shell left behind when the agent exits
/// (`exec "$SHELL" -li`). Used on the tmux path, where the session must
/// outlive the agent to stay reattachable; the direct-spawn path respawns a
/// shell in-process instead.
pub fn agent_script(cmd: &AgentCommand, family: ShellFamily) -> LaunchLine {
    worktrees::launch_script(
        family,
        &cmd.program.to_string_lossy(),
        &cmd.args,
        &cmd.env,
    )
}

/// Args after `tmux` for the client the pane runs. tmux splits its argv on a
/// bare `;` argument, so each invocation is a small command sequence.
///
/// Every path disables the status bar and enables mouse reporting **for that
/// session only** (`set-option -t NAME status off` / `mouse on`) so
/// openOrchestra's embedded terminals stay clean and scrollable without ever
/// touching the user's global tmux config or their other sessions — both
/// options are set before the client attaches. Mouse mode is what makes the
/// scroll wheel work: tmux runs on the alternate screen, so without it the
/// wheel is inert (there is no host scrollback to fall back on).
///
/// - `attach_only` (restore of a live session): `set-option … ; attach-session`.
///   No `new-session`: on a session that already exists `-A` attaches
///   immediately and would re-attach again after the user detaches, trapping the
///   pane. The set-option here also migrates sessions made before the bar was
///   hidden.
/// - otherwise (fresh tab, newly-minted unique name): `new-session -A -d …`
///   creates it *detached* (the name can't already exist, so `-A` never attaches
///   early), then `set-option`, then `attach-session` as the pane's foreground
///   client. `-c CWD`, one `-e K=V` per `env` entry, and the optional
///   `$SHELL -lic SCRIPT` agent command ride on the new-session.
///
/// `env` becomes the session's inherited environment, so the pane's shell has
/// `HARNESS_*` from its first prompt without anything being typed into it. It
/// is ignored on the `attach_only` path: the session already exists with the
/// environment it was created with, and `set-environment` would only reach
/// panes created later, not the shell already running.
///
/// The agent's line is quoted for the user's login shell (`$SHELL`); for a
/// shell whose quoting the app does not know, its values ride in as
/// `HARNESS_ARG_<n>` variables with the rest of `env`.
pub fn client_args(
    session: &str,
    cwd: &Path,
    command: Option<&AgentCommand>,
    attach_only: bool,
    env: &[(String, String)],
) -> Vec<String> {
    client_args_in(&LoginShell::current(), session, cwd, command, attach_only, env)
}

/// [`client_args`] for the login shell `shell`.
pub fn client_args_in(
    shell: &LoginShell,
    session: &str,
    cwd: &Path,
    command: Option<&AgentCommand>,
    attach_only: bool,
    env: &[(String, String)],
) -> Vec<String> {
    // Exact: a bare name would also pick a session it is a prefix of.
    let target = pane_target(session);
    if attach_only {
        return vec![
            "set-option".into(),
            "-t".into(),
            target.clone(),
            "status".into(),
            "off".into(),
            ";".into(),
            "set-option".into(),
            "-t".into(),
            target.clone(),
            "mouse".into(),
            "on".into(),
            ";".into(),
            "attach-session".into(),
            "-t".into(),
            target.clone(),
        ];
    }
    let mut args = vec![
        "new-session".into(),
        "-A".into(),
        "-d".into(),
        "-s".into(),
        session.into(),
        "-c".into(),
        cwd.to_string_lossy().into_owned(),
    ];
    let launch = command.map(|cmd| agent_script(cmd, shell.family()));
    // Sorted so the argv is stable across runs (and testable); tmux takes one
    // -e per variable. No shell quoting here — tmux receives argv directly.
    let mut env: Vec<_> = env
        .iter()
        .chain(launch.iter().flat_map(|l| l.env.iter()))
        .collect();
    env.sort_by(|a, b| a.0.cmp(&b.0));
    for (k, v) in env {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    }
    if let Some(launch) = &launch {
        // The user's own shell, login + interactive, so the agent starts with
        // the environment their terminal would have given it (see
        // `worktrees::interactive_login_command`).
        let (program, shell_args) = shell.interactive_command(&launch.script);
        args.push(program);
        args.extend(shell_args);
    }
    args.extend([
        ";".into(),
        "set-option".into(),
        "-t".into(),
        target.clone(),
        "status".into(),
        "off".into(),
        ";".into(),
        "set-option".into(),
        "-t".into(),
        target.clone(),
        "mouse".into(),
        "on".into(),
    ]);
    if let Some(cmd) = command {
        // Mark the session as an agent's, so a restart can tell a running
        // agent from a shell even when the launch line is a user override
        // whose start command names no known program (see
        // `missing_agent_keys`). `new-session -A` on an existing session
        // re-marks it, which is harmless.
        args.extend([
            ";".into(),
            "set-option".into(),
            "-t".into(),
            target.clone(),
            AGENT_OPTION.into(),
            cmd.label.clone(),
            ";".into(),
            "set-option".into(),
            "-t".into(),
            target.clone(),
            "@oo_program".into(),
            cmd.program.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        ]);
    }
    args.extend([
        ";".into(),
        "attach-session".into(),
        "-t".into(),
        target.clone(),
    ]);
    args
}

/// Session user option naming the agent a session was started for.
pub const AGENT_OPTION: &str = "@oo_agent";

/// Parse `tmux ls -F '#{session_name}'` output into session names.
pub fn parse_sessions(ls_output: &str) -> Vec<String> {
    ls_output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `name` is among the live sessions.
pub fn is_live(name: &str, live: &[String]) -> bool {
    live.iter().any(|s| s == name)
}

/// Parse `tmux list-panes -a -F '#{session_name} #{pane_pid}'` into
/// `(session_name, pane_pid)` pairs. Session names never contain a space (they
/// are our slugged keys), so the pid is whatever follows the last space; a
/// malformed or empty line is skipped rather than guessed at.
pub fn parse_session_panes(output: &str) -> Vec<(String, u32)> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (name, pid) = line.rsplit_once(' ')?;
            let pid: u32 = pid.trim().parse().ok()?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), pid))
        })
        .collect()
}

use std::process::Command;

/// The tmux client to run: `tmux` on PATH, or on Windows, where there is no
/// tmux, the bundled `oo-session` (`crates/oo-session`), which speaks the
/// same commands for everything in this file. Every tmux invocation in the
/// app goes through this, so the rest of the app is the same on both.
#[cfg(not(windows))]
pub fn program() -> String {
    "tmux".to_string()
}

#[cfg(windows)]
pub fn program() -> String {
    static PROGRAM: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut cached = PROGRAM.lock().unwrap_or_else(|e| e.into_inner());
    // Another build's cleanup can delete our copy while none of our
    // sessions runs it (`stable_copy`): then copy it again.
    if let Some(program) = cached.as_deref()
        && std::path::Path::new(program).is_file()
    {
        return program.to_string();
    }
    let program = windows_backend::resolve()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "oo-session".to_string());
    *cached = Some(program.clone());
    program
}

/// Finding `oo-session.exe`, and running it from a copy.
#[cfg(windows)]
mod windows_backend {
    use std::path::{Path, PathBuf};

    /// `oo-session.exe` beside the app (or, for `cargo test`, beside the
    /// test binary's `deps` folder), or `$OO_SESSION_BIN`.
    ///
    /// Each session's host keeps running the exe it was started from, and
    /// Windows will not overwrite a running exe, so a rebuild or a
    /// reinstall would fail while any session lives. Sessions are therefore
    /// run from a copy under `%LOCALAPPDATA%\openOrchestra\oo-session\`,
    /// one per build (size + mtime); copies no longer running are removed.
    pub fn resolve() -> Option<PathBuf> {
        if let Some(bin) = std::env::var_os("OO_SESSION_BIN") {
            return Some(PathBuf::from(bin));
        }
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let source = [dir.join("oo-session.exe"), dir.parent()?.join("oo-session.exe")]
            .into_iter()
            .find(|p| p.is_file())?;
        Some(stable_copy(&source).unwrap_or(source))
    }

    fn stable_copy(source: &Path) -> Option<PathBuf> {
        let meta = source.metadata().ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("openOrchestra")
            .join("oo-session");
        let stamp = format!("{}-{mtime}", meta.len());
        let target = root.join(&stamp).join("oo-session.exe");
        if !target.is_file() {
            std::fs::create_dir_all(target.parent()?).ok()?;
            let partial = target.with_extension(format!("partial-{}", std::process::id()));
            std::fs::copy(source, &partial).ok()?;
            if std::fs::rename(&partial, &target).is_err() && !target.is_file() {
                let _ = std::fs::remove_file(&partial);
                return None;
            }
        }
        // Windows Terminal's ConPTY, when bundled beside the app: the host
        // loads `conpty.dll` from its own folder, which runs `OpenConsole.exe`
        // from there. Copied whenever missing (it may be added after the exe).
        for companion in ["conpty.dll", "OpenConsole.exe"] {
            let (from, to) = (source.with_file_name(companion), target.with_file_name(companion));
            if from.is_file() && !to.is_file() {
                let partial = to.with_extension(format!("partial-{}", std::process::id()));
                if std::fs::copy(&from, &partial).is_ok() && std::fs::rename(&partial, &to).is_err() {
                    let _ = std::fs::remove_file(&partial);
                }
            }
        }
        // Older builds' copies: a running one cannot be deleted, and stays
        // (with its conpty.dll, which its host holds open). One that an
        // open, idle app of that build still names is copied back by its
        // `program`.
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                if entry.file_name() != stamp.as_str() {
                    let _ = std::fs::remove_file(entry.path().join("oo-session.exe"))
                        .and_then(|_| std::fs::remove_dir_all(entry.path()));
                }
            }
        }
        Some(target)
    }
}

/// Whether the tmux client ([`program`]) runs. Cached by the caller (checked
/// once at startup); cheap enough to compute directly here.
pub fn has_tmux() -> bool {
    let mut command = Command::new(program());
    command.arg("-V");
    no_window(&mut command);
    command.output().map(|o| o.status.success()).unwrap_or(false)
}

/// Windows: a console program started from the app must not flash a console
/// window. Nothing elsewhere.
fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Says the client is UTF-8 whatever the locale (`tmux -u`). Started from
/// Finder or the Dock the app has no `LANG`; tmux takes such a client for
/// non-UTF-8 and writes every control character of its output as `_`, the
/// tabs our listings are split on included, so [`pane_commands`] read no
/// rows and every task agent showed STOPPED while it ran. Not for
/// oo-session, which reads its first word as the command.
fn utf8_client(command: &mut Command) {
    #[cfg(not(windows))]
    command.arg("-u");
    #[cfg(windows)]
    let _ = command;
}

/// Names of currently-live tmux sessions. Empty on any error (no server yet,
/// tmux missing) — callers treat "unknown" as "not live", which restores fresh.
pub fn live_sessions() -> Vec<String> {
    let out = run_bounded(&["ls", "-F", "#{session_name}"], LIST_TIMEOUT);
    match out {
        Some(o) if o.status.success() => parse_sessions(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

/// [`live_sessions`], telling a failed listing apart from no sessions:
/// `Some(empty)` when no server is running, `None` when tmux could not be
/// asked (timed out, other error). For callers that would act on absence,
/// such as revoking what a listing doesn't show. Blocking: run off-thread.
pub fn try_live_sessions() -> Option<Vec<String>> {
    let out = run_bounded(&["ls", "-F", "#{session_name}"], LIST_TIMEOUT)?;
    if out.status.success() {
        return Some(parse_sessions(&String::from_utf8_lossy(&out.stdout)));
    }
    no_server(&String::from_utf8_lossy(&out.stderr)).then(Vec::new)
}

/// Whether `stderr` from a failed listing says no server is running (so
/// there are no sessions), rather than some other failure. A socket that
/// can't be reached for another reason (permission denied, say) may still
/// have a server behind it, so that is "don't know".
fn no_server(stderr: &str) -> bool {
    stderr.contains("no server running")
        || (stderr.contains("error connecting to") && stderr.contains("No such file or directory"))
}

/// Give a freshly spawned client time to create its session before eviction can detach it.
pub(crate) fn wait_for_session(name: &str) {
    let target = format!("={name}");
    let deadline = std::time::Instant::now() + LIST_TIMEOUT;
    while let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) {
        if run_bounded(&["has-session", "-t", &target], remaining)
            .is_none_or(|out| out.status.success())
        {
            return;
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(50)));
    }
}

/// `(session_name, pane_pid)` for every pane the tmux server holds.
///
/// `Err` when tmux is missing, the server does not answer, or the command
/// fails. An empty `Ok` means tmux answered and has no panes. Callers that
/// decide an agent is dead must not treat those the same: an empty list is
/// evidence, a failure is not.
pub fn list_session_panes() -> Result<Vec<(String, u32)>, ()> {
    panes_from_listing(run_bounded(
        &["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"],
        LIST_TIMEOUT,
    ))
}

/// `(pane_pid, every process in the pane's job)` per session. Only oo-session
/// (Windows) knows `#{pane_job_pids}`; tmux leaves it empty, so this is empty.
#[cfg_attr(not(windows), allow(dead_code))] // only the Windows Ports sample asks
pub fn session_jobs() -> Vec<(u32, Vec<u32>)> {
    match run_bounded(
        &["list-panes", "-a", "-F", "#{pane_pid} #{pane_job_pids}"],
        LIST_TIMEOUT,
    ) {
        Some(o) if o.status.success() => parse_session_jobs(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

fn parse_session_jobs(out: &str) -> Vec<(u32, Vec<u32>)> {
    out.lines()
        .filter_map(|l| {
            let (pane, pids) = l.trim().split_once(' ')?;
            let members: Vec<u32> = pids.split(',').filter_map(|p| p.trim().parse().ok()).collect();
            Some((pane.parse().ok()?, members)).filter(|(_, m)| !m.is_empty())
        })
        .collect()
}

fn panes_from_listing(out: Option<std::process::Output>) -> Result<Vec<(String, u32)>, ()> {
    match out {
        Some(output) if output.status.success() => Ok(parse_session_panes(
            &String::from_utf8_lossy(&output.stdout),
        )),
        _ => Err(()),
    }
}

/// `(session_name, pane_start_command)` for every pane the tmux server holds.
/// Tab-separated: a start command can contain spaces but never a tab of ours.
pub fn session_start_commands() -> Vec<(String, String)> {
    let out = run_bounded(
        &[
            "list-panes",
            "-a",
            "-F",
            "#{session_name}\t#{pane_start_command}",
        ],
        LIST_TIMEOUT,
    );
    match out {
        Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(n, c)| (n.to_string(), c.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Tab ids of live sessions that belong to `worktree_key` but are not in
/// `known`, ascending. These are sessions the saved tab list lost track of
/// (e.g. another app instance overwrote it) whose agents are still running.
/// The suffix after the key's prefix must be all digits, so a key that is a
/// prefix of another key's slug never claims that key's sessions.
pub fn orphan_tab_ids(worktree_key: &str, live: &[String], known: &[u64]) -> Vec<u64> {
    let prefix = session_prefix(worktree_key);
    let mut ids: Vec<u64> = live
        .iter()
        .filter_map(|name| name.strip_prefix(&prefix))
        .filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|rest| rest.parse().ok())
        .filter(|id| !known.contains(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Which agent a session was started with, read from its start command
/// (`agent_script` quotes the program path: `'/…/claude' '--flag' …`). A plain
/// shell tab has an empty start command. `None` for shells and agents this
/// build cannot name; such a session still reattaches, as a shell tab.
pub fn agent_from_start_command(cmd: &str) -> Option<(AgentKind, &'static str)> {
    use AgentKind as K;
    const PROGRAMS: [(&str, K); 8] = [
        ("claude", K::ClaudeCode),
        ("codex", K::Codex),
        ("opencode", K::OpenCode),
        ("kimi", K::Kimi),
        ("grok", K::Grok),
        ("muse", K::Muse),
        ("agy", K::Antigravity),
        ("pi", K::Pi),
    ];
    use crate::platform::{OS, Os};
    // Windows: `'C:\…\claude.exe'`, or a POSIX-form path from Git Bash.
    let separators: &[char] = match OS {
        Os::Windows => &['/', '\\'],
        Os::Mac | Os::Linux => &['/'],
    };
    PROGRAMS.into_iter().find_map(|(prog, kind)| {
        OS.executable_names(prog)
            .iter()
            .any(|name| {
                cmd.contains(&format!("'{name}'"))
                    || separators.iter().any(|s| cmd.contains(&format!("{s}{name}'")))
            })
            .then_some((kind, prog))
    })
}

/// What [`missing_agent_keys`] needs to know about one tmux pane.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneInfo {
    pub session: String,
    /// Foreground process name (`zsh` once an agent has exited).
    pub current: String,
    /// Started for an agent: tagged with [`AGENT_OPTION`], or (older,
    /// untagged sessions) a start command naming a known agent program.
    pub agent_session: bool,
    /// The pane's own process is still the login shell running the launch
    /// script ([`agent_script`]): it has not reached the script's closing
    /// `exec "$SHELL" -li`, so the agent it started has not exited. Unlike
    /// [`Self::current`] this does not depend on the agent leading the
    /// terminal's foreground process group, which it need not (a launch
    /// shell without job control, a wrapper that runs the agent as a child).
    pub launch_running: bool,
}

/// One entry per tmux pane. `None` when tmux could not be asked (no server, timed out), so callers can
/// tell "nothing is running" from "don't know" and not flag every agent as
/// stopped on a hiccup.
pub fn pane_commands() -> Option<Vec<PaneInfo>> {
    let out = run_bounded(
        &[
            "list-panes",
            "-a",
            "-F",
            "#{session_name}\t#{pane_current_command}\t#{pane_pid}\t#{@oo_agent}\t#{pane_start_command}",
        ],
        LIST_TIMEOUT,
    )?;
    if !out.status.success() {
        // No server at all is a real answer: nothing is running.
        let err = String::from_utf8_lossy(&out.stderr);
        return (err.contains("no server running") || err.contains("No such file")).then(Vec::new);
    }
    let rows: Vec<(PaneInfo, Option<u32>)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(5, '\t');
            let session = it.next()?.to_string();
            let current = it.next()?.to_string();
            let pid = it.next()?.trim().parse::<u32>().ok();
            let tag = it.next().unwrap_or("");
            let start = it.next().unwrap_or("");
            let agent_session = !tag.is_empty() || agent_from_start_command(start).is_some();
            let info = PaneInfo {
                session,
                current,
                agent_session,
                launch_running: false,
            };
            Some((info, pid))
        })
        .collect();
    let agent_pids: Vec<u32> = rows
        .iter()
        .filter(|(p, _)| p.agent_session && p.session.starts_with("harness_"))
        .filter_map(|(_, pid)| *pid)
        .collect();
    let args = process_args(&agent_pids);
    Some(
        rows.into_iter()
            .map(|(mut info, pid)| {
                info.launch_running = pid
                    .and_then(|pid| args.get(&pid))
                    .is_some_and(|a| runs_launch_script(a));
                info
            })
            .collect(),
    )
}

/// Each of `pids`' command line (`ps -o args`), for [`runs_launch_script`].
/// Empty when `ps` fails, which leaves only the foreground check.
#[cfg(not(windows))]
fn process_args(pids: &[u32]) -> std::collections::HashMap<u32, String> {
    if pids.is_empty() {
        return Default::default();
    }
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let mut command = Command::new("ps");
    command.args(["-ww", "-o", "pid=,args=", "-p", &list]);
    // `ps -p` exits 1 when one of the pids is gone; what it printed still holds.
    run_command_bounded(command, LIST_TIMEOUT)
        .map(|o| parse_process_args(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// oo-session's panes are not login shells running [`agent_script`].
#[cfg(windows)]
fn process_args(_pids: &[u32]) -> std::collections::HashMap<u32, String> {
    Default::default()
}

#[cfg_attr(windows, allow(dead_code))]
fn parse_process_args(out: &str) -> std::collections::HashMap<u32, String> {
    out.lines()
        .filter_map(|l| {
            let (pid, args) = l.trim_start().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, args.trim().to_string()))
        })
        .collect()
}

/// Whether a pane process's command line `args` is the login shell still
/// running its launch script (`$SHELL -lic '<agent>; exec "$SHELL" -li'`,
/// see `interactive_login_command`), not the shell the script ends in
/// (`$SHELL -li`).
#[cfg_attr(windows, allow(dead_code))]
fn runs_launch_script(args: &str) -> bool {
    args.split_whitespace()
        .skip(1)
        .take_while(|a| a.starts_with('-'))
        .any(|a| a == "-lic" || a == "-lc")
}

/// What [`missing_agent_keys`] saw of pane key `key`'s sessions, for the log
/// line that says why a pane was marked stopped.
pub fn describe_panes(key: &str, panes: &[PaneInfo]) -> String {
    let prefix = session_prefix(key);
    let rows: Vec<String> = panes
        .iter()
        .filter(|p| p.session.starts_with(&prefix))
        .map(|p| {
            format!(
                "{} current={:?} agent_session={} launch_running={}",
                p.session, p.current, p.agent_session, p.launch_running
            )
        })
        .collect();
    if rows.is_empty() {
        "no session".to_string()
    } else {
        rows.join("; ")
    }
}

/// A login/interactive shell, i.e. what an agent session drops to when the
/// agent exits (`agent_script` ends in `exec "$SHELL" -li`).
pub fn is_shell(command: &str) -> bool {
    let command = command.trim_start_matches('-');
    matches!(
        command,
        "zsh" | "bash" | "fish" | "sh" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "login"
    ) || crate::platform::CURRENT.extra_shells.contains(&command)
}

/// Which of `expected` pane keys have no agent running. A key has a running
/// agent when one of its sessions was started with an agent command and is
/// not back at its shell (the agent quit, leaving the session's shell): its
/// foreground is not a shell, or its launch shell is still waiting on the
/// agent (see [`PaneInfo::launch_running`]).
pub fn missing_agent_keys(
    expected: &[String],
    panes: &[PaneInfo],
) -> std::collections::BTreeSet<String> {
    expected
        .iter()
        .filter(|key| {
            let prefix = session_prefix(key);
            !panes.iter().any(|p| {
                p.session.strip_prefix(&prefix).is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
                }) && p.agent_session
                    && (!is_shell(&p.current) || p.launch_running)
            })
        })
        .cloned()
        .collect()
}

/// Tear down a session (used on explicit tab close). Best-effort. The
/// target is exact: a bare `harness_x_1` would end `harness_x_12` when
/// `harness_x_1` is already gone.
pub fn kill_session(name: &str) {
    let _ = run_bounded(&["kill-session", "-t", &exact_target(name)], LIST_TIMEOUT);
}

/// `name` as an exact session target: a bare name also matches any session
/// it is a prefix of.
pub fn exact_target(name: &str) -> String {
    format!("={name}")
}

/// Whether session `name` exists (exact match); `None` when tmux did not
/// answer or failed for another reason (a socket it may not reach, say),
/// so the session may still be there. No server running counts as not
/// existing.
pub fn session_exists(name: &str) -> Option<bool> {
    let out = run_bounded(&["has-session", "-t", &exact_target(name)], LIST_TIMEOUT)?;
    has_session_answer(out.status.success(), &String::from_utf8_lossy(&out.stderr))
}

/// What `has-session` said: there, gone (no such session, or no server),
/// or `None` for any other failure.
fn has_session_answer(success: bool, stderr: &str) -> Option<bool> {
    if success {
        Some(true)
    } else if stderr.contains("can't find session") || stderr.contains("session not found") || no_server(stderr) {
        Some(false)
    } else {
        None
    }
}

/// End session `name` (exact match) and confirm it is gone: an error when
/// it is still there or tmux did not answer. Blocking: run off-thread.
pub fn kill_session_exact(name: &str) -> Result<(), String> {
    let _ = run_bounded(&["kill-session", "-t", &exact_target(name)], LIST_TIMEOUT);
    match session_exists(name) {
        Some(false) => Ok(()),
        Some(true) => Err(format!("its tmux session {name} is still running")),
        None => Err(format!("tmux did not answer, so its session {name} may still be running")),
    }
}

/// Run `tmux <args>` and wait at most `timeout` for it. A tmux client can
/// block indefinitely (one `send-keys` sat for minutes waiting on the server
/// and, being called on the UI thread, froze the whole app), so anything that
/// talks to tmux on a path the user is waiting on goes through here. On
/// timeout the client is killed and `None` returned.
pub fn run_bounded(args: &[&str], timeout: std::time::Duration) -> Option<std::process::Output> {
    let mut command = Command::new(program());
    utf8_client(&mut command);
    #[cfg(test)]
    test_server::route(&mut command, args);
    command.args(args);
    no_window(&mut command);
    let out = run_command_bounded(command, timeout);
    if out.is_none() {
        log::warn!(
            "tmux {} timed out after {timeout:?}",
            args.first().unwrap_or(&"")
        );
    }
    out
}

/// [`run_bounded`] for any command. Stdout and stderr are read while it
/// runs: a listing bigger than the pipe (`session_jobs` grows with every
/// process in every session, and a Windows pipe holds 4 KiB) would
/// otherwise block the client until the deadline.
fn run_command_bounded(
    mut command: Command,
    timeout: std::time::Duration,
) -> Option<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let read_all = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout = read_all(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read_all(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                // The readers are left to finish at EOF; joining them could
                // outlast the deadline if anything else holds the pipes.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Listing/killing sessions: these run on the UI thread during restore.
const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a `send-keys` may take before we give up on it.
const SEND_KEYS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Pause between typing a line and pressing Enter. Codex treats an Enter that
/// arrives within a paste burst as part of the paste, leaving the line unsent
/// in its input box.
const ENTER_AFTER_TEXT: std::time::Duration = std::time::Duration::from_millis(300);

/// Run `f` while holding `session`'s typing lock: one line (text, pause,
/// Enter) at a time per session, whichever thread types it, so two writers
/// (the hub, the A2A worker, a helper's prompt, PR news, the factory) can't
/// merge their lines in one input box. Other sessions don't wait.
fn with_typing_lock<T>(session: &str, f: impl FnOnce() -> T) -> T {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    let lock = {
        let mut locks = LOCKS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Only sessions being typed into keep an entry.
        locks.retain(|_, l| l.strong_count() > 0);
        match locks.get(session).and_then(Weak::upgrade) {
            Some(l) => l,
            None => {
                let l = Arc::new(Mutex::new(()));
                locks.insert(session.to_string(), Arc::downgrade(&l));
                l
            }
        }
    };
    let _one = lock.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// `name` as a pane target: the active pane of session `name` exactly. A
/// bare name also matches any session it is a prefix of, so text for a
/// session that is gone could land in another one.
pub fn pane_target(name: &str) -> String {
    format!("{}:", exact_target(name))
}

/// `send-keys` typing `text` literally into `session`'s pane. `--`: a line
/// starting with `-` is text, not more flags (tmux and oo-session both stop
/// parsing flags there).
fn type_text_args(session: &str, text: &str) -> Vec<String> {
    let target = pane_target(session);
    ["send-keys", "-t", &target, "-l", "--", text].map(String::from).to_vec()
}

/// `send-keys` pressing one key, by its tmux name, in `session`'s pane.
fn key_args(session: &str, key: &str) -> Vec<String> {
    let target = pane_target(session);
    ["send-keys", "-t", &target, key].map(String::from).to_vec()
}

/// `display-message` printing `format` for `session`'s pane.
fn pane_format_args(session: &str, format: &str) -> Vec<String> {
    let target = pane_target(session);
    ["display-message", "-p", "-t", &target, format].map(String::from).to_vec()
}

/// Leave copy mode in `session`'s pane: one argv, no command string for tmux
/// to parse again. tmux refuses it (harmlessly) when the pane is in no mode.
fn cancel_copy_args(session: &str) -> Vec<String> {
    let target = pane_target(session);
    ["send-keys", "-X", "-t", &target, "cancel"].map(String::from).to_vec()
}

/// [`run_bounded`] for an owned argv.
fn run_argv(args: &[String], timeout: std::time::Duration) -> Option<std::process::Output> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_bounded(&args, timeout)
}

/// Type `command`, pause, then press Enter, in `session`. The caller holds
/// its typing lock. Enter is skipped if the text did not go through, so a
/// half-delivered line is never submitted (and Enter alone never submits
/// what the user was typing). `still_ok` is asked again before Enter.
fn type_line(session: &str, command: &str, still_ok: impl Fn() -> bool) -> bool {
    let typed = run_argv(&type_text_args(session, command), SEND_KEYS_TIMEOUT)
        .is_some_and(|o| o.status.success());
    if !typed {
        log::warn!("send-keys to {session} failed or timed out; not pressing Enter");
        return false;
    }
    std::thread::sleep(ENTER_AFTER_TEXT);
    if !still_ok() {
        log::warn!("{session} changed while a line was typed; not pressing Enter");
        return false;
    }
    run_argv(&key_args(session, "Enter"), SEND_KEYS_TIMEOUT).is_some_and(|o| o.status.success())
}

/// Send a command line to a live session and press Enter. Best-effort and
/// bounded; callers on the UI thread should still run it off-thread. Enter is
/// skipped if the text did not go through. Lines to one session never
/// interleave ([`with_typing_lock`]).
pub fn send_keys(session: &str, command: &str) -> bool {
    with_typing_lock(session, || type_line(session, command, || true))
}

/// Press one key, by its tmux name (`Escape`, `Enter`), in a live session.
/// Nothing is typed and Enter is not pressed. Best-effort and bounded;
/// callers on the UI thread should still run it off-thread.
pub fn send_key(session: &str, key: &str) -> bool {
    run_argv(&key_args(session, key), SEND_KEYS_TIMEOUT).is_some_and(|o| o.status.success())
}

/// The program in the foreground of `session`'s pane (`zsh` once an agent
/// has exited). `None` when tmux did not answer or the session is gone.
pub fn foreground_command(session: &str) -> Option<String> {
    run_argv(
        &pane_format_args(session, "#{pane_current_command}"),
        std::time::Duration::from_secs(1),
    )
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// A pane's foreground command is a program, not a shell (the agent's CLI
/// once it is up; a shell when it has not started or has exited).
pub fn foreground_is_agent(command: &str) -> bool {
    let command = command.trim();
    !command.is_empty() && !is_shell(command)
}

/// Whether the program `current` in the foreground of a pane whose session
/// was started for the agent program `expected` (its `@oo_program`; empty:
/// not an agent's session) is that agent, on `os`. A shell never is.
/// `launch_running` says whether the pane's launch script is still running,
/// for a CLI whose process has another name (an interpreted one, a wrapper).
fn agent_leads_pane(
    os: crate::platform::Os,
    current: &str,
    expected: &str,
    launch_running: impl FnOnce() -> bool,
) -> bool {
    use crate::platform::Os;
    let shell = is_shell(current)
        || crate::platform::Profile::of(os).extra_shells.iter().any(|s| s.eq_ignore_ascii_case(current));
    if current.is_empty() || shell || expected.is_empty() {
        return false;
    }
    if current == expected {
        return true;
    }
    match os {
        Os::Mac | Os::Linux => launch_running(),
        // oo-session can't show a process's arguments, and its foreground is
        // the first program under the session's shells (`node` for an
        // npm-installed CLI). The session was started for this agent, and a
        // shell is never taken for it.
        Os::Windows => true,
    }
}

/// What [`send_keys_to_agent`] came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTyping {
    Sent,
    /// A shell (or nothing) is in the pane's foreground: nothing typed.
    NotAgent,
    /// tmux did not say what runs there (or the session is gone): nothing
    /// typed.
    Unknown,
    /// The agent is in the foreground but the keys were not taken.
    Failed,
}

/// [`send_keys`], but only while a program other than a shell leads the
/// pane: checked under the session's typing lock right before the text
/// goes in, and again before Enter. A line meant for an agent CLI is never
/// run by the shell left behind when it exits.
pub fn send_keys_to_agent(session: &str, line: &str) -> AgentTyping {
    let agent_up = || {
        let out = run_argv(&pane_format_args(session,
            "#{pane_current_command}\t#{@oo_program}\t#{@oo_agent}\t#{pane_pid}\t#{pane_start_command}"),
            std::time::Duration::from_secs(1))?;
        if !out.status.success() { return None; }
        let line = String::from_utf8_lossy(&out.stdout);
        let mut fields = line.trim_end_matches(['\n', '\r']).splitn(5, '\t');
        let current = fields.next()?.trim();
        let current = current.strip_suffix(".exe").unwrap_or(current);
        let program = fields.next()?;
        let tag = fields.next()?;
        let pid = fields.next()?.parse::<u32>().ok();
        let start = fields.next()?;
        let expected = if program.is_empty() {
            agent_from_start_command(start).map(|(_, prog)| prog).unwrap_or(tag)
        } else {
            program
        };
        Some(agent_leads_pane(crate::platform::OS, current, expected, || {
            pid.is_some_and(|pid| process_args(&[pid]).get(&pid).is_some_and(|args| runs_launch_script(args)))
        }))
    };
    with_typing_lock(session, || match agent_up() {
        None => AgentTyping::Unknown,
        Some(false) => AgentTyping::NotAgent,
        Some(true) if type_line(session, line, || agent_up() == Some(true)) => AgentTyping::Sent,
        Some(true) => AgentTyping::Failed,
    })
}

/// [`send_keys`] to a session a new tab is still creating: wait (up to 4s,
/// listings included) for it to exist, then a moment more for its shell to
/// draw a prompt, or the line vanishes into a missing session. Whether the
/// line was typed. Blocks; run it off the UI thread.
///
/// One line only: rapid multi-line dumps race fish/zsh and leave later
/// commands unexecuted in the typeahead buffer.
pub fn send_keys_when_live(session: &str, command: &str) -> bool {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(4);
    let live = loop {
        if is_live(session, &live_sessions()) {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if live {
        std::thread::sleep(Duration::from_millis(400));
    } else {
        log::warn!("{session} was not listed within 4s; trying to type into it anyway");
    }
    send_keys(session, command)
}

/// Queue [`send_keys`] on a single background worker and return at once.
/// Never block the UI thread on tmux; one worker (not a thread per call) keeps
/// lines to the same session in order, so two messages cannot interleave.
pub fn send_keys_async(session: &str, command: &str) {
    use std::sync::{Mutex, OnceLock, mpsc};
    static WORKER: OnceLock<Mutex<mpsc::Sender<(String, String)>>> = OnceLock::new();
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(String, String)>();
        std::thread::Builder::new()
            .name("tmux-send-keys".into())
            .spawn(move || {
                for (session, command) in rx {
                    send_keys(&session, &command);
                }
            })
            .expect("spawn tmux send-keys worker");
        Mutex::new(tx)
    });
    if let Ok(tx) = tx.lock() {
        let _ = tx.send((session.to_string(), command.to_string()));
    }
}

/// Whether the session's active pane is in a tmux mode (copy mode, entered by
/// scrolling up or drag-selecting). `false` on any error.
pub fn pane_in_mode(session: &str) -> bool {
    run_argv(
        &pane_format_args(session, "#{pane_in_mode}"),
        std::time::Duration::from_millis(500),
    )
    .is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "1")
}

/// Leave copy mode if the pane is in it; a no-op otherwise.
pub fn cancel_copy_mode(session: &str) {
    let _ = run_argv(&cancel_copy_args(session), std::time::Duration::from_millis(500));
}

#[cfg(test)]
pub(crate) mod test_server {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::process::Command;

    thread_local! {
        static ROUTE: RefCell<Option<(PathBuf, Vec<Vec<String>>)>> = const { RefCell::new(None) };
    }

    /// Prepend this thread's private socket, if any, and record `args`.
    pub(super) fn route(command: &mut Command, args: &[&str]) {
        ROUTE.with(|r| {
            if let Some((socket, log)) = r.borrow_mut().as_mut() {
                command.arg("-S").arg(&*socket);
                log.push(args.iter().map(|a| a.to_string()).collect());
            }
        });
    }

    /// A private tmux server for this thread; killed on drop.
    #[cfg(unix)]
    pub(crate) struct PrivateServer {
        dir: tempfile::TempDir,
        socket: PathBuf,
    }

    #[cfg(unix)]
    impl PrivateServer {
        pub(crate) fn start() -> Self {
            let dir = tempfile::Builder::new()
                .prefix("oo-t4-")
                .tempdir_in("/tmp")
                .unwrap();
            let socket = dir.path().join("s");
            ROUTE.with(|r| *r.borrow_mut() = Some((socket.clone(), Vec::new())));
            PrivateServer { dir, socket }
        }

        /// Start detached session `name` running `program` (no login shell).
        pub(crate) fn session(&self, name: &str, program: &str) {
            let ok = Command::new("tmux")
                .args(["-f", "/dev/null", "-S"])
                .arg(&self.socket)
                .args(["new-session", "-d", "-x", "80", "-y", "24", "-s", name, program])
                .env("HOME", self.dir.path())
                .env_remove("TMUX")
                .status()
                .is_ok_and(|s| s.success());
            assert!(ok, "could not start {name} on the private server");
        }

        /// What session `name`'s pane shows.
        pub(crate) fn screen(&self, name: &str) -> String {
            let out = Command::new("tmux")
                .arg("-S")
                .arg(&self.socket)
                .args(["capture-pane", "-p", "-t", &format!("={name}:")])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        /// Every tmux command this thread ran through the app's wrappers.
        pub(crate) fn commands(&self) -> Vec<Vec<String>> {
            ROUTE.with(|r| r.borrow().as_ref().map(|(_, l)| l.clone()).unwrap_or_default())
        }

        pub(crate) fn clear_commands(&self) {
            ROUTE.with(|r| {
                if let Some((_, l)) = r.borrow_mut().as_mut() {
                    l.clear();
                }
            });
        }
    }

    #[cfg(unix)]
    impl Drop for PrivateServer {
        fn drop(&mut self) {
            ROUTE.with(|r| *r.borrow_mut() = None);
            let _ = Command::new("tmux")
                .arg("-S")
                .arg(&self.socket)
                .arg("kill-server")
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_agent_session_s_cli_leads_its_pane_on_every_os_and_a_shell_never_does() {
        use crate::platform::Os;
        for os in [Os::Mac, Os::Linux, Os::Windows] {
            // The CLI itself, under its own name.
            assert!(super::agent_leads_pane(os, "codex", "codex", || false), "{os:?}");
            // A shell, an empty foreground or a session no agent was started
            // for: never, launch script or not.
            for shell in ["bash", "zsh", "-zsh", "sh", "fish"] {
                assert!(!super::agent_leads_pane(os, shell, "codex", || true), "{os:?} {shell}");
            }
            assert!(!super::agent_leads_pane(os, "", "codex", || true), "{os:?}");
            assert!(!super::agent_leads_pane(os, "node", "", || true), "{os:?}");
        }
        // An npm-installed CLI shows as `node`: on macOS and Linux its launch
        // script must still be running (read from the process's arguments).
        for os in [Os::Mac, Os::Linux] {
            assert!(super::agent_leads_pane(os, "node", "codex", || true), "{os:?}");
            assert!(!super::agent_leads_pane(os, "node", "codex", || false), "{os:?}");
        }
        // Windows' sessions can't show a process's arguments: there a
        // program other than a shell in an agent's session is its CLI.
        assert!(super::agent_leads_pane(Os::Windows, "node", "codex", || false));
        assert!(super::agent_leads_pane(Os::Windows, "claude", "claude", || false));
        for shell in ["cmd", "powershell", "PowerShell", "pwsh", "bash"] {
            assert!(!super::agent_leads_pane(Os::Windows, shell, "codex", || true), "{shell}");
        }
    }

    use super::*;
    use std::path::PathBuf;

    /// Every `-t` value in `argv` names session `name` exactly (`=name`,
    /// optionally followed by `:`).
    #[cfg(unix)]
    fn targets_exactly(argv: &[String], name: &str) -> bool {
        let exact = [format!("={name}"), format!("={name}:")];
        argv.windows(2)
            .filter(|w| w[0] == "-t")
            .all(|w| exact.contains(&w[1]))
    }

    #[cfg(unix)]
    #[test]
    fn every_pane_command_targets_its_session_exactly() {
        if !has_tmux() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let server = test_server::PrivateServer::start();
        server.session("harness_k_12", "cat");
        let name = "harness_k_12";
        send_keys(name, "hello");
        send_key(name, "Escape");
        pane_in_mode(name);
        cancel_copy_mode(name);
        let _ = foreground_command(name);
        let commands = server.commands();
        assert!(commands.len() >= 6, "{commands:?}");
        for argv in &commands {
            assert!(argv.iter().any(|a| a == "-t"), "no target: {argv:?}");
            assert!(targets_exactly(argv, name), "inexact target: {argv:?}");
            // No tmux command is re-parsed from a string.
            assert!(!argv.iter().any(|a| a == "if-shell"), "{argv:?}");
        }
        // The client's own commands too.
        let c = cmd();
        for a in [
            client_args(name, Path::new("/repo"), Some(&c), false, &[]),
            client_args(name, Path::new("/repo"), None, false, &[]),
            client_args(name, Path::new("/repo"), None, true, &[]),
        ] {
            assert!(targets_exactly(&a, name), "inexact target: {a:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn typing_never_reaches_a_session_whose_name_only_starts_the_same() {
        if !has_tmux() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let server = test_server::PrivateServer::start();
        // `harness_k_1` is gone; `harness_k_12` shares its prefix.
        server.session("harness_k_12", "cat");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!send_keys("harness_k_1", "meant-for-one"));
        assert!(!send_key("harness_k_1", "Enter"));
        cancel_copy_mode("harness_k_1");
        assert!(!pane_in_mode("harness_k_1"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let screen = server.screen("harness_k_12");
        assert!(!screen.contains("meant-for-one"), "{screen}");
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_typed_when_a_shell_is_in_the_foreground() {
        if !has_tmux() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let server = test_server::PrivateServer::start();
        server.session("harness_k_3", "/bin/sh");
        server.session("harness_k_4", "cat");
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(send_keys_to_agent("harness_k_3", "sample text"), AgentTyping::NotAgent);
        assert_eq!(send_keys_to_agent("harness_k_4", "sample text"), AgentTyping::NotAgent);
        assert!(run_argv(&["set-option".into(), "-t".into(), "=harness_k_4:".into(),
            "@oo_program".into(), "cat".into()], LIST_TIMEOUT).unwrap().status.success());
        assert_eq!(send_keys_to_agent("harness_k_4", "to-the-agent"), AgentTyping::Sent);
        // A session that isn't there: nothing typed (tmux answers an empty
        // foreground for it).
        assert_ne!(send_keys_to_agent("harness_k_9", "x"), AgentTyping::Sent);
        std::thread::sleep(std::time::Duration::from_millis(500));
        let shell = server.screen("harness_k_3");
        assert!(!shell.contains("typed"), "{shell}");
        assert!(server.screen("harness_k_4").contains("to-the-agent"));
        // The foreground was read before any text went in.
        server.clear_commands();
        send_keys_to_agent("harness_k_3", "again");
        let commands = server.commands();
        assert_eq!(commands.len(), 1, "{commands:?}");
        assert!(commands[0].iter().any(|a| a.contains("#{pane_current_command}")));
    }

    #[test]
    fn only_a_missing_server_reads_as_no_sessions() {
        // tmux 3.x's wording for a stale socket and for a missing one.
        assert!(no_server("no server running on /tmp/tmux-501/default\n"));
        assert!(no_server(
            "error connecting to /tmp/tmux-501/default (No such file or directory)\n"
        ));
        // A server that may be running but can't be reached is "don't
        // know", or every token outside an open tab would be revoked.
        assert!(!no_server(
            "error connecting to /tmp/tmux-501/default (Permission denied)\n"
        ));
        assert!(!no_server("error connecting to /tmp/tmux-501/default (Too many open files)\n"));
        assert!(!no_server("lost server\n"));
    }

    #[test]
    fn enter_waits_past_a_paste_burst() {
        assert!(ENTER_AFTER_TEXT >= std::time::Duration::from_millis(250));
    }

    fn cmd() -> AgentCommand {
        AgentCommand {
            program: PathBuf::from("/usr/bin/pi"),
            args: vec!["--mode".into(), "tui".into()],
            env: vec![("HARNESS_AGENT_SCHEMA".into(), "/tmp/a b/schema".into())],
            label: "pi".into(),
        }
    }

    #[test]
    fn session_name_is_prefixed_and_sanitized() {
        let n = session_name("acme/fix.bug:v2", 7);
        assert!(n.starts_with("harness_"), "got {n}");
        assert!(
            n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "illegal char in {n}"
        );
        assert!(n.ends_with("_7"), "tab id should be in the name: {n}");
    }

    #[test]
    fn session_name_is_stable_and_unique() {
        assert_eq!(session_name("k", 1), session_name("k", 1));
        assert_ne!(session_name("k", 1), session_name("k", 2));
        assert_ne!(session_name("a", 1), session_name("b", 1));
    }

    #[test]
    fn a_failed_pane_listing_is_not_an_empty_session_list() {
        let failed = std::process::Command::new("sh")
            .args(["-c", "exit 1"])
            .output()
            .unwrap();
        let empty = std::process::Command::new("sh")
            .args(["-c", "true"])
            .output()
            .unwrap();
        let rows = std::process::Command::new("sh")
            .args(["-c", "printf 'harness_wt_1 4321\\n'"])
            .output()
            .unwrap();
        assert!(panes_from_listing(None).is_err());
        assert!(panes_from_listing(Some(failed)).is_err());
        assert_eq!(
            panes_from_listing(Some(empty)).unwrap(),
            Vec::<(String, u32)>::new()
        );
        assert_eq!(
            panes_from_listing(Some(rows)).unwrap(),
            vec![("harness_wt_1".to_string(), 4321)]
        );
    }

    #[test]
    fn session_jobs_pair_each_pane_with_its_processes() {
        // oo-session fills the list; tmux leaves it empty, and that pane is
        // dropped rather than reported with no processes.
        let jobs = parse_session_jobs("38128 38128,90388,85784,94080\n4321 \njunk\n");
        assert_eq!(jobs, vec![(38128, vec![38128, 90388, 85784, 94080])]);
    }

    #[test]
    fn parse_session_panes_pairs_names_with_pids_and_skips_junk() {
        let out =
            "harness_wtA_1 4321\nharness_wtA_2 4400\nmy-session 12\n\n  \nbroken-line\nname 99x\n";
        let panes = parse_session_panes(out);
        assert_eq!(
            panes,
            vec![
                ("harness_wtA_1".to_string(), 4321),
                ("harness_wtA_2".to_string(), 4400),
                ("my-session".to_string(), 12),
            ],
            "well-formed rows parse; blank/no-pid/non-numeric rows drop"
        );
    }

    #[test]
    fn every_session_name_starts_with_its_key_prefix() {
        // The resource monitor attributes a live session back to a worktree by
        // this prefix, so it must be exactly what `session_name` is built from.
        let key = "acme/fix.bug:v2";
        let prefix = session_prefix(key);
        assert_eq!(prefix, "harness_acme-fix-bug-v2_");
        for tab in [1u64, 7, 999] {
            assert!(
                session_name(key, tab).starts_with(&prefix),
                "session name for tab {tab} must carry the key prefix"
            );
        }
        // A different key must not share the prefix, or two worktrees' usage
        // would merge.
        assert!(!session_name("other", 1).starts_with(&prefix));
    }

    // Muse's hooks ride in one `-c hooks=<json>` argument holding both
    // quote kinds (JSON's `"`, the quoted shim path's `'`). It must reach the
    // program byte for byte through the pane's shell, and the hook command
    // in it must give the shim back its path and the tab's values.
    #[cfg(unix)]
    #[test]
    fn a_muse_launch_reaches_muse_intact_through_the_shell() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("it's state");
        let fake = dir.path().join("bin").join("muse");
        std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
        std::fs::write(&fake, "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rt = agent_runtime::MuseRuntime::new(&state);
        rt.materialize_shim().unwrap();
        let worktree = dir.path().join("it's a $(tree)");
        let no_settings = dir.path().join("config/muse/settings.json");
        let cmd = rt.prepare_launch_with(
            AgentCommand {
                program: fake,
                args: vec!["--".into(), "fix \"this\" & that's it".into()],
                env: vec![
                    ("HARNESS_AGENT_TAB_ID".into(), "12".into()),
                    ("HARNESS_AGENT_WORKTREE".into(), worktree.to_string_lossy().into_owned()),
                    ("HARNESS_REMOTE_SESSION".into(), "harness_wt_12".into()),
                ],
                label: "muse".into(),
            },
            std::slice::from_ref(&no_settings),
        );
        assert_eq!(cmd.args[0], "-c");
        for shell in ["/bin/sh", "/bin/zsh"] {
            // sh is always there; zsh isn't on every Unix.
            if shell != "/bin/sh" && !std::path::Path::new(shell).exists() {
                continue;
            }
            let out = std::process::Command::new(shell)
                .args(["-c", &agent_command_line(&cmd, ShellFamily::Posix).script])
                .output()
                .unwrap();
            assert!(out.status.success(), "{shell}");
            let got: Vec<String> = out
                .stdout
                .split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8(a.to_vec()).unwrap())
                .collect();
            assert_eq!(got, cmd.args, "{shell}");
            let hooks: serde_json::Value =
                serde_json::from_str(got[1].strip_prefix("hooks=").unwrap()).unwrap();
            let line = hooks["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
            // The hook command itself is a shell line Muse runs: its words
            // come back as the shim's path and the hex-encoded tab,
            // worktree and session.
            let words = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf '%s\\0' {}", line.strip_prefix("node ").unwrap())])
                .output()
                .unwrap()
                .stdout;
            let words: Vec<&[u8]> = words.split(|b| *b == 0).filter(|a| !a.is_empty()).collect();
            let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
            let (tab, wt, session) = (hex("12"), hex(&worktree.to_string_lossy()), hex("harness_wt_12"));
            assert_eq!(
                words,
                [
                    rt.shim_path().to_string_lossy().as_bytes(),
                    b"--tab-hex",
                    tab.as_bytes(),
                    b"--worktree-hex",
                    wt.as_bytes(),
                    b"--session-hex",
                    session.as_bytes(),
                ]
            );
        }
    }

    /// `name` on PATH.
    #[cfg(unix)]
    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    }

    /// A stand-in agent in `dir` that writes each argument, then the
    /// `HARNESS_V1`/`HARNESS_V2` values, NUL-terminated, to `dir/out`; and a
    /// stand-in `$SHELL` for the line's closing `exec`.
    #[cfg(unix)]
    fn stand_in_agent(dir: &Path) -> AgentCommand {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("agent's bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("agent");
        let out = dir.join("out");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\0' \"$a\"; done; \
                 printf 'env:%s\\0' \"$HARNESS_V1\" \"$HARNESS_V2\"; }} > {}\n",
                shell_quote(&out.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let after = dir.join("after");
        std::fs::write(&after, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&after, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The positions untrusted text takes on a real launch: task context
        // as a system prompt, the first turn after `--`, env values.
        let text = "it's \\ \\' \"q\" $HOME `x` ; a && b\nnext line é";
        AgentCommand {
            program,
            args: vec![
                "--system-prompt".into(),
                format!("context: {text}"),
                "--".into(),
                format!("brief: {text}"),
            ],
            env: vec![
                ("HARNESS_V1".into(), format!("v1 {text}")),
                ("HARNESS_V2".into(), String::new()),
            ],
            label: "agent".into(),
        }
    }

    #[cfg(unix)]
    fn read_back(dir: &Path) -> Vec<String> {
        let raw = std::fs::read(dir.join("out")).unwrap();
        let mut words: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|w| String::from_utf8(w.to_vec()).unwrap())
            .collect();
        assert_eq!(words.pop().as_deref(), Some(""));
        words
    }

    #[cfg(unix)]
    fn expected_words(cmd: &AgentCommand) -> Vec<String> {
        cmd.args
            .iter()
            .cloned()
            .chain(cmd.env.iter().map(|(_, v)| format!("env:{v}")))
            .collect()
    }

    /// The agent's launch line, as the pane's login shell runs it, hands
    /// the agent every argument and env value intact under sh, bash, zsh,
    /// fish (when on PATH) and a shell the app does not know.
    #[cfg(unix)]
    #[test]
    fn quoted_text_stays_one_argument_under_every_login_shell() {
        let scratch = tempfile::tempdir().unwrap();
        // A shell named nothing the app knows: its line carries no text.
        let unknown = scratch.path().join("oo-unknown-shell");
        std::os::unix::fs::symlink("/bin/sh", &unknown).unwrap();
        let mut shells: Vec<PathBuf> = vec!["/bin/sh".into(), unknown.clone()];
        shells.extend(["bash", "zsh", "fish"].iter().filter_map(|n| on_path(n)));
        for shell in shells {
            let dir = tempfile::tempdir().unwrap();
            let cmd = stand_in_agent(dir.path());
            let login = LoginShell::new(shell.to_string_lossy());
            let launch = agent_script(&cmd, login.family());
            if shell == unknown {
                assert_eq!(login.family(), ShellFamily::Unknown);
                assert!(!launch.script.contains("it's"), "{}", launch.script);
            }
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let out = std::process::Command::new(&shell)
                .args(["-c", &launch.script])
                .envs(launch.env.iter().map(|(k, v)| (k, v)))
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env("ZDOTDIR", &home)
                .env("SHELL", dir.path().join("after"))
                .env_remove("BASH_ENV")
                .env_remove("ENV")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}: {}",
                shell.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(read_back(dir.path()), expected_words(&cmd), "{}", shell.display());
        }
    }

    /// For a shell the app does not know, the values reach the agent
    /// through tmux (`new-session -e`), multi-line ones included, and the
    /// session's start command carries none of them. Private tmux socket.
    #[cfg(unix)]
    #[test]
    fn launch_values_ride_tmux_env_for_an_unknown_login_shell() {
        if on_path("tmux").is_none() {
            eprintln!("tmux not on PATH; skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let unknown = dir.path().join("oo-unknown-shell");
        std::os::unix::fs::symlink("/bin/sh", &unknown).unwrap();
        let cmd = stand_in_agent(dir.path());
        let login = LoginShell::new(unknown.to_string_lossy());
        let args = client_args_in(&login, "oo_test_unknown", dir.path(), Some(&cmd), false, &[]);
        let first_sep = args.iter().position(|a| a == ";").unwrap();
        let start = args[first_sep - 1].clone();
        for text in cmd.args.iter().chain(cmd.env.iter().map(|(_, v)| v)) {
            assert!(text.len() < 3 || !start.contains(text.as_str()), "{start}");
        }
        assert!(!start.contains("it's"), "{start}");
        assert!(args.iter().any(|a| a.starts_with("HARNESS_ARG_0=")), "{args:?}");
        let socket = dir.path().join("tmux.sock");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let status = std::process::Command::new("tmux")
            .args(["-f", "/dev/null", "-S"])
            .arg(&socket)
            .args(&args[..first_sep])
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("SHELL", dir.path().join("after"))
            .env_remove("TMUX")
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !dir.path().join("out").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        let _ = std::process::Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .arg("kill-server")
            .stderr(std::process::Stdio::null())
            .status();
        assert_eq!(read_back(dir.path()), expected_words(&cmd));
    }

    #[test]
    fn shell_quote_escapes_single_quotes_and_spaces() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[cfg(unix)]
    #[test]
    fn a_multi_line_quoted_argument_survives_the_launch_line() {
        // A task brief rides on the agent's command line as its first turn:
        // newlines, both quote kinds and `$` must reach the agent untouched.
        let brief = "Fix the login.\nKeep \"remember me\" and Omar's 'quick' path; $HOME `x`";
        let line = agent_command_line(&AgentCommand {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                "printf %s \"$1\"".into(),
                "sh".into(),
                brief.into(),
            ],
            env: Vec::new(),
            label: "sh".into(),
        }, ShellFamily::Posix);
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &line.script])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), brief);
    }

    #[test]
    fn agent_script_inlines_env_quotes_argv_and_execs_shell() {
        let s = agent_script(&cmd(), ShellFamily::Posix).script;
        assert!(s.contains("HARNESS_AGENT_SCHEMA='/tmp/a b/schema'"), "{s}");
        assert!(s.contains("'/usr/bin/pi' '--mode' 'tui'"), "{s}");
        // `-li`, not `-l`: the replacement shell is only guaranteed to read
        // `.zshrc` if it is interactive, and relying on "stdin happens to be a
        // tty" is what made this class of bug invisible in the first place.
        assert!(s.trim_end().ends_with(r#"exec "$SHELL" -li"#), "{s}");
    }

    #[test]
    fn the_agent_runs_under_a_login_interactive_shell() {
        // The whole point: `sh -lc` never reads `.zshrc`, so the agent started
        // without the user's exports, aliases or version-manager shims — and
        // with a PATH that /etc/profile's path_helper had reordered.
        let c = cmd();
        let a = client_args("harness_k_7", Path::new("/repo"), Some(&c), false, &[]);
        let first_sep = a.iter().position(|x| x == ";").expect("command separator");
        let shell = LoginShell::current();
        let (program, args) =
            shell.interactive_command(&agent_script(&c, shell.family()).script);
        assert_eq!(
            a[first_sep - 3],
            program,
            "must be the user's shell, not sh: {a:?}"
        );
        assert_eq!(
            a[first_sep - 2],
            args[0],
            "must be login + interactive: {a:?}"
        );
        assert_ne!(a[first_sep - 3], "sh", "sh reorders PATH via path_helper");
        assert_ne!(a[first_sep - 2], "-lc", "-lc skips .zshrc");
    }

    // The status bar is hidden per-session before the client attaches. Helper:
    // the sub-slice `set-option -t NAME status off` must appear, and the session
    // must never be told `status on` (a change that would outlive the pane).
    fn hides_status_bar(a: &[String], session: &str) -> bool {
        let session = pane_target(session);
        let session = session.as_str();
        a.windows(5)
            .any(|w| w == ["set-option", "-t", session, "status", "off"])
            && !a
                .windows(5)
                .any(|w| w == ["set-option", "-t", session, "status", "on"])
    }

    // Scroll works in a tmux pane only when the session requests mouse
    // reporting; the client sets it per-session, scoped like `status off`.
    fn enables_mouse(a: &[String], session: &str) -> bool {
        let session = pane_target(session);
        let session = session.as_str();
        a.windows(5)
            .any(|w| w == ["set-option", "-t", session, "mouse", "on"])
    }

    #[test]
    fn client_args_fresh_agent() {
        let c = cmd();
        let a = client_args("harness_k_7", Path::new("/repo"), Some(&c), false, &[]);
        // Fresh tab creates the session detached so `set-option` can run before
        // the attach — `-A -d` on a brand-new name won't attach early.
        assert_eq!(a[0], "new-session");
        assert_eq!(a[1], "-A");
        assert_eq!(a[2], "-d");
        assert!(a.iter().any(|x| x == "-c"), "cwd flag missing: {a:?}");
        assert!(a.iter().any(|x| x == "/repo"));
        assert!(a.iter().any(|x| x == "harness_k_7"));
        // The agent script rides on the new-session command, before the first `;`.
        let first_sep = a.iter().position(|x| x == ";").expect("command separator");
        assert!(a[first_sep - 1].contains("/usr/bin/pi"));
        // Ends by attaching as the pane's foreground client.
        assert_eq!(a[a.len() - 3], "attach-session");
        assert_eq!(a[a.len() - 1], "=harness_k_7:");
        assert!(
            hides_status_bar(&a, "harness_k_7"),
            "status bar not hidden: {a:?}"
        );
    }

    #[test]
    fn client_args_fresh_shell_has_no_command() {
        let a = client_args("harness_k_9", Path::new("/repo"), None, false, &[]);
        assert!(a.iter().any(|x| x == "-c"));
        // No command at all: tmux then spawns `default-shell` itself, as a
        // login shell on a tty — already interactive, so it reads `.zshrc`.
        // Wrapping it would only add a redundant shell level.
        assert!(
            !a.iter().any(|x| x == "-lc" || x == "-lic"),
            "shell tab must not be wrapped in a `-c` shell: {a:?}"
        );
        assert!(
            hides_status_bar(&a, "harness_k_9"),
            "status bar not hidden: {a:?}"
        );
    }

    #[test]
    fn client_args_passes_env_to_new_session_so_the_shell_inherits_it() {
        let env = vec![
            ("HARNESS_WORKTREE".to_string(), "/wt/a b".to_string()),
            ("HARNESS_BRANCH".to_string(), "feat/x".to_string()),
        ];
        let a = client_args("harness_k_4", Path::new("/repo"), None, false, &env);
        // One -e per var, sorted, unquoted — tmux gets argv, not a shell line.
        let es: Vec<&String> = a
            .iter()
            .enumerate()
            .filter(|(i, _)| i > &0 && a[i - 1] == "-e")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            es,
            vec!["HARNESS_BRANCH=feat/x", "HARNESS_WORKTREE=/wt/a b"]
        );
        // On new-session, before the command sequence separator.
        let first_sep = a.iter().position(|x| x == ";").expect("separator");
        assert!(a[..first_sep].iter().any(|x| x == "-e"), "{a:?}");
    }

    #[test]
    fn client_args_attach_only_ignores_env() {
        // A live session already has the environment it was created with, and
        // set-environment would not reach the shell already running in it.
        let env = vec![("HARNESS_BRANCH".to_string(), "feat/x".to_string())];
        let a = client_args("harness_k_5", Path::new("/repo"), None, true, &env);
        assert!(!a.iter().any(|x| x == "-e"), "{a:?}");
    }

    #[test]
    fn client_args_attach_only_sets_status_then_attaches() {
        let a = client_args("harness_k_7", Path::new("/repo"), None, true, &[]);
        assert_eq!(
            a,
            vec![
                "set-option",
                "-t",
                "=harness_k_7:",
                "status",
                "off",
                ";",
                "set-option",
                "-t",
                "=harness_k_7:",
                "mouse",
                "on",
                ";",
                "attach-session",
                "-t",
                "=harness_k_7:",
            ]
        );
        // No new-session on restore: it would attach early and trap the pane.
        assert!(
            !a.iter().any(|x| x == "new-session"),
            "restore must not re-create: {a:?}"
        );
    }

    #[test]
    fn client_args_enable_mouse_so_the_wheel_scrolls() {
        // Every path must turn on mouse reporting for its session — without it
        // tmux (always on the alternate screen) leaves the scroll wheel inert.
        let c = cmd();
        let fresh_agent = client_args("harness_k_1", Path::new("/repo"), Some(&c), false, &[]);
        let fresh_shell = client_args("harness_k_2", Path::new("/repo"), None, false, &[]);
        let restored = client_args("harness_k_3", Path::new("/repo"), None, true, &[]);
        assert!(
            enables_mouse(&fresh_agent, "harness_k_1"),
            "{fresh_agent:?}"
        );
        assert!(
            enables_mouse(&fresh_shell, "harness_k_2"),
            "{fresh_shell:?}"
        );
        assert!(enables_mouse(&restored, "harness_k_3"), "{restored:?}");
        // Scoped to our session only — never a global `set -g`.
        assert!(
            !fresh_agent.iter().any(|x| x == "-g"),
            "must not touch global config"
        );
    }

    #[test]
    fn parse_sessions_and_is_live() {
        let out = "harness_k_1\nharness_k_2\nother\n";
        let live = parse_sessions(out);
        assert_eq!(live, vec!["harness_k_1", "harness_k_2", "other"]);
        assert!(is_live("harness_k_2", &live));
        assert!(!is_live("harness_k_9", &live));
        assert!(parse_sessions("").is_empty());
    }

    // Windows has no tmux; `program()` is the bundled oo-session there.
    #[cfg(not(windows))]
    #[test]
    fn has_tmux_matches_which() {
        let via_which = std::process::Command::new("which")
            .arg("tmux")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert_eq!(has_tmux(), via_which);
    }

    #[test]
    fn orphan_ids_are_this_keys_unknown_sessions_only() {
        let key = "task:t:member:@coordinator";
        let live: Vec<String> = [
            "harness_task-t-member--coordinator_338",
            "harness_task-t-member--coordinator_339",
            "harness_task-t-member--coordinator_342",
            "harness_task-t-member--coordinator_x9",
            "harness_task-t-member--coordinator_extra_5",
            "harness_task-t-member-repo-t_341",
            "harness_main-repo_1",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(orphan_tab_ids(key, &live, &[339, 342]), vec![338]);
        assert!(orphan_tab_ids(key, &live, &[338, 339, 342]).is_empty());
    }

    #[test]
    fn agent_is_read_from_the_quoted_program_in_the_start_command() {
        let claude = r#"/bin/zsh -lic "HARNESS_TASK_CONTEXT='/x/agent-context.md' '/Users/u/.local/bin/claude' '--permission-mode' 'auto'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(claude).map(|a| a.0),
            Some(AgentKind::ClaudeCode)
        );
        let pi = r#"/bin/zsh -lic "'/opt/bin/pi' '--mode' 'tui'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(pi).map(|a| a.0),
            Some(AgentKind::Pi)
        );
        let grok = r#"/bin/zsh -lic "'/Users/u/.grok/bin/grok' '--permission-mode' 'auto'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(grok).map(|a| a.0),
            Some(AgentKind::Grok)
        );
        let muse = r#"/bin/zsh -lic "'/Users/u/.local/bin/muse' '-c' 'hooks={}'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(muse).map(|a| a.0),
            Some(AgentKind::Muse)
        );
        let agy = r#"/bin/zsh -lic "'/Users/u/.local/bin/agy' '--mode' 'accept-edits'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(agy).map(|a| a.0),
            Some(AgentKind::Antigravity)
        );
        assert_eq!(agent_from_start_command(""), None);
        // A path that merely contains a program name is not that program.
        assert_eq!(agent_from_start_command("'/home/pilot/run.sh'"), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_agent_paths_name_their_agent() {
        // As oo-session reports it: the script double-quoted, `\` escaped.
        let claude = r#""C:\\Program Files\\Git\\bin\\bash.exe" -lic "'C:\\Users\\u\\.local\\bin\\claude.exe' '--permission-mode' 'auto'; exec \"\$SHELL\" -li""#;
        assert_eq!(
            agent_from_start_command(claude).map(|a| a.0),
            Some(AgentKind::ClaudeCode)
        );
        assert_eq!(
            agent_from_start_command("'/c/Users/u/bin/codex.exe'").map(|a| a.0),
            Some(AgentKind::Codex)
        );
        assert_eq!(agent_from_start_command(r"'C:\tools\pilot.exe'"), None);
        assert!(is_shell("bash") && is_shell("pwsh") && !is_shell("claude"));
    }

    /// Against the bundled oo-session on a private label: a session started
    /// with `client_args` (minus the attach) is listed, answers the pane
    /// queries the app makes, takes `send-keys`, and is gone after
    /// `kill-session`. Skipped when oo-session.exe was not built.
    #[cfg(windows)]
    #[test]
    fn oo_session_round_trip() {
        use std::time::{Duration, Instant};
        if !has_tmux() {
            return;
        }
        let label = format!("oo-test-{}", std::process::id());
        // A failed assertion must not leave the session's host running.
        struct KillServer<'a>(&'a str);
        impl Drop for KillServer<'_> {
            fn drop(&mut self) {
                let _ = run_bounded(&["-L", self.0, "kill-server"], Duration::from_secs(10));
            }
        }
        let _cleanup = KillServer(&label);
        let run = |args: &[&str]| {
            let mut all = vec!["-L", label.as_str()];
            all.extend_from_slice(args);
            run_bounded(&all, Duration::from_secs(10)).expect("oo-session ran")
        };
        let session = session_name("k", 3);
        let dir = tempfile::tempdir().unwrap();
        let mut args = client_args(&session, dir.path(), None, false, &[]);
        let attach = args.iter().position(|a| a == "attach-session").unwrap();
        args.truncate(attach - 1);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run(&argv);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let ls = run(&["ls", "-F", "#{session_name}"]);
        assert_eq!(parse_sessions(&String::from_utf8_lossy(&ls.stdout)), vec![session.clone()]);
        let panes = run(&["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"]);
        let panes = parse_session_panes(&String::from_utf8_lossy(&panes.stdout));
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].0, session);
        assert!(panes[0].1 > 0);
        let mode = run(&["display-message", "-p", "-t", &session, "#{pane_in_mode}"]);
        assert_eq!(String::from_utf8_lossy(&mode.stdout).trim(), "0");

        assert!(run(&["send-keys", "-t", &session, "-l", "echo oo-$((6*7))"]).status.success());
        assert!(run(&["send-keys", "-t", &session, "Enter"]).status.success());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let screen = run(&["capture-pane", "-p", "-t", &session]);
            // The output line, not the echoed command.
            if String::from_utf8_lossy(&screen.stdout)
                .lines()
                .any(|l| l.trim() == "oo-42")
            {
                break;
            }
            assert!(Instant::now() < deadline, "the typed command never ran");
            std::thread::sleep(Duration::from_millis(200));
        }

        assert!(run(&["kill-session", "-t", &session]).status.success());
        let ls = run(&["ls"]);
        assert!(ls.status.success() && ls.stdout.is_empty());
    }

    // Needs real tmux (`wait-for`); oo-session has no such command.
    #[test]
    fn lines_to_one_session_never_interleave() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::new()));
        let writers: Vec<_> = (0..4)
            .map(|i| {
                let log = log.clone();
                std::thread::spawn(move || {
                    with_typing_lock("typing-test-one", || {
                        log.lock().unwrap().push(format!("text {i}"));
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        log.lock().unwrap().push(format!("enter {i}"));
                    })
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 8);
        for pair in log.chunks(2) {
            let i = pair[0].strip_prefix("text ").expect("text first");
            assert_eq!(pair[1], format!("enter {i}"), "{log:?}");
        }
    }

    #[test]
    fn another_session_does_not_wait() {
        let (tx, rx) = std::sync::mpsc::channel();
        with_typing_lock("typing-test-a", || {
            // Typing into another session while this one is held.
            let other = std::thread::spawn(move || {
                with_typing_lock("typing-test-b", || tx.send(()).unwrap())
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("the other session waited");
            other.join().unwrap();
        });
    }

    #[cfg(not(windows))]
    #[cfg(unix)]
    #[test]
    fn only_a_clear_answer_says_a_session_is_gone() {
        // As tmux 3.8 prints them.
        assert_eq!(has_session_answer(true, ""), Some(true));
        assert_eq!(has_session_answer(false, "can't find session: nope\n"), Some(false));
        assert_eq!(
            has_session_answer(false, "error connecting to /private/tmp/tmux-501/x (No such file or directory)\n"),
            Some(false)
        );
        assert_eq!(has_session_answer(false, "no server running on /tmp/tmux-501/default\n"), Some(false));
        // A server it cannot reach may still be running the session.
        assert_eq!(
            has_session_answer(false, "error connecting to /tmp/tmux-501/default (Permission denied)\n"),
            None
        );
        assert_eq!(has_session_answer(false, "something else\n"), None);
    }

    #[test]
    fn run_bounded_reads_output_bigger_than_the_pipe() {
        // 1 MiB, far past any pipe buffer: the client must not stall on it.
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 1048576 /dev/zero; echo done >&2"]);
        let out = run_command_bounded(command, std::time::Duration::from_secs(5))
            .expect("a client writing a large listing timed out");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 1 << 20);
        assert_eq!(out.stderr, b"done\n");
    }

    #[test]
    fn run_bounded_gives_up_on_a_hung_client() {
        if !has_tmux() {
            return;
        }
        // A private server, so the user's sessions are never touched.
        let sock = format!("oo-test-{}", std::process::id());
        let ok = run_bounded(
            &["-L", &sock, "new-session", "-d", "-s", "t", "sleep 30"],
            std::time::Duration::from_secs(5),
        )
        .is_some_and(|o| o.status.success());
        assert!(ok, "could not start a private tmux server");
        // `wait-for` blocks until signalled; nobody signals it.
        let start = std::time::Instant::now();
        let got = run_bounded(
            &["-L", &sock, "wait-for", "never"],
            std::time::Duration::from_millis(300),
        );
        let _ = run_bounded(
            &["-L", &sock, "kill-server"],
            std::time::Duration::from_secs(2),
        );
        assert!(got.is_none(), "a hung tmux client must time out");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn an_agent_is_missing_unless_a_session_is_still_running_it() {
        let key = "task:t:member:repo/t".to_string();
        let row = |name: &str, cur: &str, agent: bool| PaneInfo {
            session: name.to_string(),
            current: cur.to_string(),
            agent_session: agent,
            launch_running: false,
        };
        let expected = vec![key.clone()];
        // Running: an agent session whose foreground is the agent (Claude
        // shows its version as the process name).
        assert!(
            missing_agent_keys(
                &expected,
                &[row("harness_task-t-member-repo-t_7", "2.1.325", true)]
            )
            .is_empty()
        );
        // The agent quit: same session, back at its shell.
        assert_eq!(
            missing_agent_keys(
                &expected,
                &[row("harness_task-t-member-repo-t_7", "zsh", true)]
            )
            .len(),
            1
        );
        assert_eq!(
            missing_agent_keys(
                &expected,
                &[row("harness_task-t-member-repo-t_7", "-zsh", true)]
            )
            .len(),
            1
        );
        // Only a shell tab (e.g. after a reboot), even one running something.
        assert_eq!(
            missing_agent_keys(
                &expected,
                &[row("harness_task-t-member-repo-t_3", "cargo", false)]
            )
            .len(),
            1
        );
        // Another key's agent does not count.
        assert_eq!(
            missing_agent_keys(
                &expected,
                &[row("harness_task-t-member-other-t_7", "2.1.325", true)]
            )
            .len(),
            1
        );
        // Nothing at all.
        assert_eq!(missing_agent_keys(&expected, &[]).len(), 1);
    }

    #[test]
    fn an_agent_under_a_shell_in_the_foreground_is_still_running() {
        // The launch shell leads the foreground group (the agent is its
        // child in the same group), so tmux names the shell; the launch
        // script has not ended, so the agent has not exited.
        let key = "task:t:member:repo/t".to_string();
        let pane = |launch_running: bool| PaneInfo {
            session: "harness_task-t-member-repo-t_7".to_string(),
            current: "fish".to_string(),
            agent_session: true,
            launch_running,
        };
        assert!(missing_agent_keys(std::slice::from_ref(&key), &[pane(true)]).is_empty());
        assert_eq!(missing_agent_keys(&[key], &[pane(false)]).len(), 1);
    }

    #[test]
    fn the_launch_script_is_told_from_the_shell_it_ends_in() {
        let script = "/bin/zsh -lic 'claude' '--' 'go'; exec \"$SHELL\" -li";
        assert!(runs_launch_script(script));
        assert!(runs_launch_script("/bin/sh -lc 'pi'; exec \"$SHELL\" -li"));
        // After the agent exits: the script's closing exec.
        assert!(!runs_launch_script("/bin/zsh -li"));
        assert!(!runs_launch_script("-zsh"));
        // An agent's own `-lc`-looking argument is not the shell's flag.
        assert!(!runs_launch_script("/opt/bin/claude --model x -lc"));
        let parsed = parse_process_args("  123 /bin/zsh -lic 'claude'\n 45 /bin/zsh -li\nbad\n");
        assert_eq!(parsed[&123], "/bin/zsh -lic 'claude'");
        assert_eq!(parsed[&45], "/bin/zsh -li");
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn agent_sessions_are_tagged_shell_sessions_are_not() {
        let tagged = |args: &[String]| {
            args.windows(2)
                .any(|w| w[0] == AGENT_OPTION && w[1] == "pi")
        };
        let agent = client_args("s_1", Path::new("/tmp"), Some(&cmd()), false, &[]);
        assert!(tagged(&agent), "{agent:?}");
        // The tag is set before attaching (attach-session blocks until detach).
        let tag_at = agent.iter().position(|a| a == AGENT_OPTION).unwrap();
        let attach_at = agent.iter().position(|a| a == "attach-session").unwrap();
        assert!(tag_at < attach_at);
        let shell = client_args("s_2", Path::new("/tmp"), None, false, &[]);
        assert!(!shell.iter().any(|a| a == AGENT_OPTION));
    }

    /// Against a real tmux server on a private socket dir (never the user's):
    /// an agent session counts as running, then as missing once the agent
    /// exits back to the session's shell. Ignored by default because it
    /// changes TMUX_TMPDIR for the whole test process; run it alone with
    /// `cargo test live_tmux_missing_agent -- --ignored`. Real tmux only:
    /// on Windows the client is oo-session, which TMUX_TMPDIR doesn't
    /// isolate, and the stand-in agent is a `#!` script
    /// (`oo_session_round_trip` covers oo-session).
    #[cfg(not(windows))]
    #[test]
    #[ignore]
    fn live_tmux_missing_agent_round_trip() {
        live_round_trip(false);
    }

    /// [`live_tmux_missing_agent_round_trip`] with the agent behind a
    /// wrapper script that runs it as a child instead of `exec`ing it: tmux
    /// then names the wrapper's shell as the foreground command the whole
    /// time the agent runs, which used to show it STOPPED. Run alone:
    /// `cargo test live_tmux_wrapped -- --ignored`.
    #[cfg(not(windows))]
    #[test]
    #[ignore]
    fn live_tmux_wrapped_agent_is_not_missing() {
        live_round_trip(true);
    }

    /// Started from Finder or the Dock the app has no `LANG`. tmux takes
    /// such a client for non-UTF-8 and writes every control character of a
    /// listing as `_`, the tabs between fields included: parsed on tabs, the
    /// listing came back empty and every task agent showed STOPPED while it
    /// ran. Run alone:
    /// `cargo test live_tmux_listing_without_a_locale -- --ignored`.
    #[cfg(not(windows))]
    #[test]
    #[ignore]
    fn live_tmux_listing_without_a_locale_keeps_its_rows() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: this test runs alone (--ignored), so no other thread reads env.
        unsafe {
            std::env::remove_var("TMUX");
            std::env::set_var("TMUX_TMPDIR", dir.path());
            for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
                std::env::remove_var(var);
            }
        }
        let pre = run_bounded(&["ls"], Duration::from_secs(2)).expect("tmux answered");
        assert!(
            !pre.status.success() && pre.stdout.is_empty(),
            "not isolated from the user's tmux server: {}",
            String::from_utf8_lossy(&pre.stdout)
        );
        let session = session_name("task:t:member:repo/t", 7);
        let made = run_bounded(
            &["new-session", "-d", "-s", &session, "sleep", "30"],
            Duration::from_secs(5),
        )
        .expect("tmux ran");
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));

        let panes = pane_commands().expect("tmux answered");
        let starts = session_start_commands();
        let _ = run_bounded(&["kill-server"], Duration::from_secs(2));

        assert!(
            panes.iter().any(|p| p.session == session),
            "the listing lost its rows: {panes:?}"
        );
        assert!(
            starts.iter().any(|(name, start)| *name == session && start.contains("sleep")),
            "the start commands lost their rows: {starts:?}"
        );
    }

    #[cfg(not(windows))]
    fn live_round_trip(wrapped: bool) {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: this test runs alone (--ignored), so no other thread reads env.
        // TMUX must go too: inside a tmux pane it names the user's server and
        // wins over TMUX_TMPDIR.
        unsafe {
            std::env::remove_var("TMUX");
            std::env::set_var("TMUX_TMPDIR", dir.path());
        }
        // Refuse to touch anything unless we really are on a fresh, private
        // server: it must have no sessions at all yet.
        let pre = run_bounded(&["ls"], Duration::from_secs(2)).expect("tmux answered");
        assert!(
            !pre.status.success() && pre.stdout.is_empty(),
            "not isolated from the user's tmux server: {}",
            String::from_utf8_lossy(&pre.stdout)
        );
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A stand-in agent named like a real one. It exits cleanly (as an
        // agent does on /exit) once `quit` appears. Python, so its process
        // name is not a shell's while it runs.
        let quit = dir.path().join("quit");
        let fake = bin.join("claude");
        std::fs::write(
            &fake,
            format!(
                "#!/usr/bin/env python3\nimport os, time\nwhile not os.path.exists({:?}):\n    time.sleep(0.1)\n",
                quit.to_string_lossy()
            ),
        )
        .unwrap();
        use os_compat::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake = if wrapped {
            let real = bin.join("claude-real");
            std::fs::rename(&fake, &real).unwrap();
            let wrapper = bin.join("claude");
            std::fs::write(&wrapper, format!("#!/bin/bash\n{:?}\ntrue\n", real.to_string_lossy())).unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            wrapper
        } else {
            fake
        };

        let key = "task:t:member:repo/t".to_string();
        let session = session_name(&key, 7);
        let cmd = AgentCommand {
            program: fake.clone(),
            args: vec![],
            env: vec![],
            label: "claude".into(),
        };
        let mut args = client_args(&session, dir.path(), Some(&cmd), false, &[]);
        // Everything before attach-session (which needs a terminal).
        let attach = args.iter().position(|a| a == "attach-session").unwrap();
        args.truncate(attach - 1);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_bounded(&argv, Duration::from_secs(5)).expect("tmux ran");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let wait_for = |want_missing: bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let panes = pane_commands().expect("tmux answered");
                let missing = missing_agent_keys(std::slice::from_ref(&key), &panes);
                if missing.contains(&key) == want_missing {
                    return panes;
                }
                assert!(
                    Instant::now() < deadline,
                    "never became missing={want_missing}: {panes:?}"
                );
                std::thread::sleep(Duration::from_millis(200));
            }
        };
        let running = wait_for(false);
        assert!(
            running
                .iter()
                .any(|p| p.session == session && p.agent_session),
            "{running:?}"
        );
        if wrapped {
            // Give the wrapper time to start its child, then check again:
            // the foreground is a shell, yet the agent is running.
            std::thread::sleep(Duration::from_secs(2));
            let panes = pane_commands().expect("tmux answered");
            let pane = panes.iter().find(|p| p.session == session).expect("the session");
            assert!(is_shell(&pane.current), "{pane:?}");
            assert!(pane.launch_running, "{pane:?}");
            assert!(missing_agent_keys(std::slice::from_ref(&key), &panes).is_empty());
        }

        // The agent quits: the session falls back to its login shell.
        std::fs::write(&quit, "").unwrap();
        let after = wait_for(true);
        assert!(
            after
                .iter()
                .any(|p| p.session == session && is_shell(&p.current)),
            "{after:?}"
        );

        let _ = run_bounded(&["kill-server"], Duration::from_secs(2));
    }
}
