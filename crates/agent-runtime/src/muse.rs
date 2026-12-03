//! The Muse Code adapter (Meta's `muse`).
//!
//! Muse's hooks take Claude Code's shape: a `hooks` block of event name →
//! `[{ "hooks": [{ "type": "command", "command": … }] }]`, with a snake_case
//! JSON payload on stdin (`hook_event_name`, `session_id`, `cwd`, …). Two
//! things differ, and they decide how this adapter wires them:
//!
//! - **Hooks run with a cleared environment** (a short allowlist: `HOME`,
//!   `PATH`, `MUSE_SESSION_ID`, …), so the `HARNESS_*` variables that tell a
//!   shim which tab it reports for never reach it, and neither does
//!   `TMUX_PANE`. The tab id, worktree and tmux session ride in the hook's
//!   own command line instead.
//! - **The hooks are this launch's alone.** `muse -c hooks=<json>` sets the
//!   user-level `hooks` setting for one run, which needs no workspace trust
//!   and writes nothing into the checkout. It replaces the user's own
//!   `hooks` block for that run, so their entries are copied into it first.
//!   When their settings can't be read, the launch goes without ours: losing
//!   the status pill is better than losing their hooks.
//!
//! **Licensing:** Muse Code is the user's own installed CLI, resolved from
//! `$PATH` and spawned as a separate process. Nothing is bundled or linked.

use std::io;
use std::path::{Path, PathBuf};

use crate::{
    install_shim, resolve_on_path, AgentCommand, AgentKind, AgentRuntime, SignalKind, WaitFidelity,
};

/// The hook shim, materialized next to the other agent assets.
const SHIM: &str = include_str!("../shims/muse-status.mjs");
/// `muse-status.mjs` imports the shared classifier from this sibling file.
const CLASSIFY_SHIM: &str = include_str!("../shims/claude-code-status.mjs");

const SHIM_FILENAME: &str = "muse-status.mjs";
const CLASSIFY_FILENAME: &str = "claude-code-status.mjs";

/// The default launch command — the one definition for this agent. No
/// permission args: Muse starts in its "Auto-review" profile, where an
/// approval judge passes routine tool calls and asks about the rest.
pub(crate) const PROGRAM: &str = "muse";
pub(crate) const DEFAULT_ARGS: &[&str] = &[];
/// The no-prompt launch of an `unattended` run, in place of [`DEFAULT_ARGS`]
/// (`muse --help`, 1.4.25): no approvals, no sandbox (a linked worktree's
/// commits write to the repo's git dir, outside it), and the workspace
/// trusted for this run only, so its trust question can't stall the stage.
/// `--yolo` would also turn on async questions.
pub(crate) const UNATTENDED_ARGS: Option<&[&str]> = Some(&[
    "--disable-approval",
    "--disable-sandbox",
    "--trust-workspace",
]);

/// The events our hooks listen to. `PermissionRequest` is Muse's "blocked
/// on you" event. `Notification` is left out: what it reports is not
/// documented, and as `waiting` it would pin the pill.
const EVENTS: [&str; 5] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
];

/// Past this many bytes the overlay is not added: tmux refuses a launch line
/// over ~16 KB, and the line also carries the env and other args.
const MAX_OVERLAY: usize = 8 * 1024;

pub struct MuseRuntime {
    state_dir: PathBuf,
}

impl MuseRuntime {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        MuseRuntime {
            state_dir: state_dir.into(),
        }
    }

    pub fn shim_path(&self) -> PathBuf {
        self.state_dir.join("shims").join(SHIM_FILENAME)
    }

    pub fn materialize_shim(&self) -> io::Result<PathBuf> {
        crate::install_remote_tab_helper(&self.state_dir)?;
        install_shim(
            &self.state_dir.join("shims").join(CLASSIFY_FILENAME),
            CLASSIFY_SHIM,
        )?;
        install_shim(&self.shim_path(), SHIM)?;
        Ok(self.shim_path())
    }
}

/// The user's Muse settings file: `$XDG_CONFIG_HOME/muse/settings.json`,
/// else `~/.config/muse/settings.json` (Muse 1.4.25 reads it there).
fn settings_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("muse").join("settings.json"))
}

/// The `hooks` block a run starts from: the user's own, or empty. `None`
/// when their settings exist but can't be read as JSON with an object (or
/// no) `hooks`: then no overlay is added at all.
fn user_hooks(settings: Option<&Path>) -> Option<serde_json::Map<String, serde_json::Value>> {
    let Some(path) = settings else {
        return Some(Default::default());
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Default::default()),
        Err(_) => return None,
    };
    let root: serde_json::Value = serde_json::from_str(&text).ok()?;
    match root.get("hooks") {
        None | Some(serde_json::Value::Null) => Some(Default::default()),
        Some(serde_json::Value::Object(hooks)) => Some(hooks.clone()),
        Some(_) => None,
    }
}

/// A shell word for the hook command line, which Muse runs through a shell.
fn quote(word: &str) -> String {
    use os_compat::Os;
    match Os::CURRENT {
        Os::Windows => format!("\"{}\"", word.replace('"', "\\\"")),
        Os::Mac | Os::Linux => format!("'{}'", word.replace('\'', r"'\''")),
    }
}

/// The value of `muse -c hooks=<value>` for one launch: `base` (the user's
/// own hooks) with an entry for our shim added under each of [`EVENTS`].
/// The shim learns the tab, worktree and tmux session from its arguments,
/// since Muse clears the environment its hooks run in.
fn hooks_overlay(
    base: serde_json::Map<String, serde_json::Value>,
    shim: &Path,
    tab: &str,
    worktree: &str,
    session: Option<&str>,
) -> serde_json::Value {
    let mut command = format!(
        "{} --tab {} --worktree {}",
        crate::node_command(shim),
        quote(tab),
        quote(worktree)
    );
    if let Some(session) = session {
        command.push_str(&format!(" --session {}", quote(session)));
    }
    let mut hooks = base;
    for event in EVENTS {
        let entry = serde_json::json!({ "hooks": [{ "type": "command", "command": command }] });
        // Not a list: theirs is left as it is, and this event goes unheard.
        if let serde_json::Value::Array(list) = hooks
            .entry(event.to_string())
            .or_insert_with(|| serde_json::json!([]))
        {
            list.push(entry);
        }
    }
    serde_json::Value::Object(hooks)
}

/// Whether `program` is the `muse` launcher, not a shell running a user's
/// override line (which takes no `-c` of ours).
fn is_muse(program: &Path) -> bool {
    program
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(PROGRAM))
}

impl MuseRuntime {
    /// [`AgentRuntime::prepare_launch`] with the settings file given, for tests.
    pub fn prepare_launch_with(&self, mut command: AgentCommand, settings: Option<&Path>) -> AgentCommand {
        if !is_muse(&command.program) {
            return command;
        }
        let env = |name: &str| {
            command
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        let (Some(tab), Some(worktree)) = (env("HARNESS_AGENT_TAB_ID"), env("HARNESS_AGENT_WORKTREE"))
        else {
            return command;
        };
        let session = env("HARNESS_REMOTE_SESSION");
        let shim = self.shim_path();
        if !shim.is_file() {
            return command;
        }
        // Their settings can't be read: no status pill this run.
        let Some(base) = user_hooks(settings) else {
            return command;
        };
        let overlay = hooks_overlay(base, &shim, &tab, &worktree, session.as_deref()).to_string();
        if overlay.len() > MAX_OVERLAY {
            return command;
        }
        // In front: a first turn's `-- <prompt>` goes last, and Muse takes
        // root options on either side of `resume`.
        command
            .args
            .splice(..0, ["-c".to_string(), format!("hooks={overlay}")]);
        command
    }
}

impl AgentRuntime for MuseRuntime {
    fn kind(&self) -> AgentKind {
        AgentKind::Muse
    }

    fn fidelity(&self) -> WaitFidelity {
        // PermissionRequest says it is blocked on you, but no run here has
        // seen one yet: not claimed as exact.
        WaitFidelity::BestEffort
    }

    fn signal_kind(&self) -> SignalKind {
        SignalKind::StatusFile
    }

    fn ignored_paths(&self) -> &'static [&'static str] {
        &[".harness/"]
    }

    fn on_spawn(&self, _worktree_root: &Path) -> io::Result<()> {
        self.materialize_shim().map(|_| ())
    }

    fn command(&self, _worktree_root: &Path) -> Option<AgentCommand> {
        Some(AgentCommand {
            program: resolve_on_path(PROGRAM)?,
            args: DEFAULT_ARGS.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            label: PROGRAM.to_string(),
        })
    }

    fn prepare_launch(&self, command: AgentCommand) -> AgentCommand {
        self.prepare_launch_with(command, settings_path().as_deref())
    }
}
