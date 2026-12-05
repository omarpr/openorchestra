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
//!   own command line instead, hex-encoded: Muse runs that line through a
//!   shell (sh, or on Windows whichever it picks), and a folder name may
//!   hold anything one of them expands. Hex is plain in all of them.
//! - **The hooks are this launch's alone.** `muse -c hooks=<json>` sets the
//!   user-level `hooks` setting for one run, which needs no workspace trust
//!   and writes nothing into the checkout. It replaces the user's own
//!   `hooks` block for that run, so ours go on only when they have none.
//!   Their hooks are not copied in beside ours: the launch line is visible
//!   to every process on the machine (`ps`) and kept in tmux's
//!   `pane_start_command`, and a hook command can carry a token. When their
//!   settings can't be read, or there is no home to find them in, the launch
//!   goes without ours too: losing the status pill is better than losing
//!   their hooks. "Their settings" is every file Muse might read, the login
//!   shell's `XDG_CONFIG_HOME` included (see `settings_candidates`). The app
//!   asks that shell once, at startup: a probe that times out leaves Muse
//!   without status until the app restarts, which is intended (it fails
//!   closed).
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

/// Every settings file the Muse in a tab might read. Muse 1.4.25 takes its
/// config dir from `XDG_CONFIG_HOME`, else `<home>/.config` (its own errors
/// read "no usable config directory from XDG_CONFIG_HOME or HOME" and
/// "neither HOME nor USERPROFILE is set"), and reads `muse/settings.json`
/// there. It runs in the user's login shell, whose `XDG_CONFIG_HOME` can
/// differ from this process's (an app started from Finder inherits none), so
/// both are candidates, and so is the home fallback either way. Empty when
/// there is nowhere to look, or the shell was asked and didn't say.
fn settings_candidates() -> Vec<PathBuf> {
    settings_candidates_from(|name| std::env::var_os(name), &crate::login_shell_config_home())
}

/// [`settings_candidates`] over an environment lookup and what the login
/// shell said of `XDG_CONFIG_HOME`, so tests need not change the process's
/// own. That Muse on Windows keeps its settings under `USERPROFILE\.config`
/// is assumed, not verified.
fn settings_candidates_from(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    login_config_home: &crate::LoginShellConfigHome,
) -> Vec<PathBuf> {
    use crate::LoginShellConfigHome as Login;
    let login = match login_config_home {
        Login::Unknown => return Vec::new(),
        // Relative: no telling where the pane's shell resolves it from.
        Login::Set(dir) if !dir.is_absolute() => return Vec::new(),
        Login::Set(dir) => Some(dir.clone()),
        Login::Unset | Login::NotAsked => None,
    };
    let set = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dirs = [
        // A relative one is invalid (the XDG spec has it ignored).
        set("XDG_CONFIG_HOME").filter(|d| d.is_absolute()),
        login,
        set("HOME").map(|h| h.join(".config")),
        set("USERPROFILE").map(|h| h.join(".config")),
    ];
    let mut out: Vec<PathBuf> = Vec::new();
    for file in dirs.into_iter().flatten().map(|d| d.join("muse").join("settings.json")) {
        if !out.contains(&file) {
            out.push(file);
        }
    }
    out
}

/// Whether our overlay may replace the user's `hooks` setting for a run:
/// only when every file Muse might read holds none (missing, no `hooks`,
/// `null` or `{}`). Hooks in any of them, one that can't be read as a JSON
/// object, or nowhere to look at all: no.
fn overlay_allowed(candidates: &[PathBuf]) -> bool {
    !candidates.is_empty() && candidates.iter().all(|path| has_no_hooks(path))
}

fn has_no_hooks(settings: &Path) -> bool {
    let text = match std::fs::read_to_string(settings) {
        Ok(text) => text,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    let Ok(serde_json::Value::Object(root)) = serde_json::from_str(&text) else {
        return false;
    };
    match root.get("hooks") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Object(hooks)) => hooks.is_empty(),
        Some(_) => false,
    }
}

/// `text` as lowercase hex of its UTF-8 bytes: the shim decodes it back.
fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

/// The value of `muse -c hooks=<value>` for one launch: an entry for our
/// shim under each of [`EVENTS`]. The shim learns the tab, worktree and tmux
/// session from its arguments, since Muse clears the environment its hooks
/// run in.
fn hooks_overlay(shim: &Path, tab: &str, worktree: &str, session: Option<&str>) -> serde_json::Value {
    let mut command = format!(
        "{} --tab-hex {} --worktree-hex {}",
        crate::node_command(shim),
        hex(tab),
        hex(worktree)
    );
    if let Some(session) = session {
        command.push_str(&format!(" --session-hex {}", hex(session)));
    }
    let entry = serde_json::json!([{ "hooks": [{ "type": "command", "command": command }] }]);
    serde_json::Value::Object(
        EVENTS
            .iter()
            .map(|event| (event.to_string(), entry.clone()))
            .collect(),
    )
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
    /// [`AgentRuntime::prepare_launch`] with the settings files Muse might
    /// read given, for tests. None given: nowhere known, so no overlay.
    pub fn prepare_launch_with(&self, mut command: AgentCommand, settings: &[PathBuf]) -> AgentCommand {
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
        // Theirs would be replaced (or can't be read): no status pill this run.
        if !overlay_allowed(settings) {
            return command;
        }
        let overlay = hooks_overlay(&shim, &tab, &worktree, session.as_deref()).to_string();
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
        self.prepare_launch_with(command, &settings_candidates())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn settings_are_looked_for_everywhere_muse_might_read_them() {
        // Absolute on every platform (`/x` isn't on Windows).
        let root = std::env::temp_dir();
        let [x, l, h, u] = ["x", "l", "h", "u"].map(|d| root.join(d).to_string_lossy().into_owned());
        let at = |vars: &[(&str, &str)], login: Option<&str>| {
            let login = login.map_or(crate::LoginShellConfigHome::NotAsked, |d| {
                crate::LoginShellConfigHome::Set(PathBuf::from(d))
            });
            settings_candidates_from(env(vars), &login)
        };
        let file = |base: &str| Path::new(base).join("muse").join("settings.json");
        let config = |base: &str| file(&Path::new(base).join(".config").to_string_lossy());
        assert_eq!(
            at(&[("XDG_CONFIG_HOME", &x), ("HOME", &h), ("USERPROFILE", &u)], Some(&l)),
            [file(&x), file(&l), config(&h), config(&u)]
        );
        // The login shell's XDG_CONFIG_HOME, when the app has none of its own.
        assert_eq!(at(&[("HOME", &h)], Some(&l)), [file(&l), config(&h)]);
        // Empty means unset; the same folder twice is looked at once.
        let h_config = Path::new(&h).join(".config").to_string_lossy().into_owned();
        assert_eq!(at(&[("XDG_CONFIG_HOME", ""), ("HOME", &h)], Some(&h_config)), [config(&h)]);
        assert_eq!(at(&[("HOME", ""), ("USERPROFILE", &u)], None), [config(&u)]);
        assert!(at(&[], None).is_empty(), "no home: nowhere to look");
        // Asked, and the shell gave no answer: it may set one we can't see.
        let home_vars = [("HOME", h.as_str())];
        let home = env(&home_vars);
        assert!(settings_candidates_from(&home, &crate::LoginShellConfigHome::Unknown).is_empty());
        assert_eq!(
            settings_candidates_from(&home, &crate::LoginShellConfigHome::Unset),
            [config(&h)]
        );
    }

    // A relative XDG_CONFIG_HOME names no folder Muse would settle on (the
    // XDG spec has it ignored). The app's own is skipped; the login shell's
    // makes where Muse looks unknown.
    #[test]
    fn a_relative_config_home_is_not_taken_as_a_place_to_look() {
        let h = std::env::temp_dir().join("h").to_string_lossy().into_owned();
        let config = Path::new(&h).join(".config").join("muse").join("settings.json");
        let vars = [("XDG_CONFIG_HOME", "rel/cfg"), ("HOME", h.as_str())];
        assert_eq!(
            settings_candidates_from(env(&vars), &crate::LoginShellConfigHome::NotAsked),
            [config]
        );
        let login = crate::LoginShellConfigHome::Set(PathBuf::from("rel/cfg"));
        assert!(settings_candidates_from(env(&vars), &login).is_empty());
    }

    // The only test that sets it: what the app records from the login
    // shell is where a real launch looks.
    #[test]
    fn a_launch_looks_in_the_login_shells_config_dir() {
        let login = &std::env::temp_dir().join("from-login-shell");
        crate::set_login_shell_config_home(crate::LoginShellConfigHome::Set(login.to_path_buf()));
        let candidates = settings_candidates();
        crate::set_login_shell_config_home(crate::LoginShellConfigHome::NotAsked);
        assert!(candidates.contains(&login.join("muse").join("settings.json")));
    }

    #[test]
    fn hex_is_the_utf8_bytes_in_lowercase() {
        assert_eq!(hex(""), "");
        assert_eq!(hex("a'$(x)"), "612724287829");
        assert_eq!(hex("é"), "c3a9");
    }
}
