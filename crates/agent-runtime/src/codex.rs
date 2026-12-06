//! The Codex adapter (§4.5, roadmap A4).
//!
//! Codex runs fully in the embedded terminal; the adapter's job is to keep the
//! sidebar pill honest about whether it is working or idle.
//!
//! **Status via hooks, not `notify`.** The old path hooked codex's `notify`
//! program, which in TUI mode only ever fired `agent-turn-complete` — turn
//! END, never turn START. So nothing wrote "running" for the second and later
//! turns and the pill was stuck on IDLE while codex was plainly working.
//! Codex 0.145 grew a Claude-Code-style hooks system, which gives us both
//! edges: `UserPromptSubmit` (turn started -> running) and `Stop` (turn
//! finished -> idle). We install those two into the user's global
//! `~/.codex/hooks.json`; the shim writes the same three-state
//! `.harness/status.json` every other adapter uses, so `StatusFileSource`
//! consumes it unchanged.
//!
//! Fidelity stays [`WaitFidelity::BestEffort`]. The hooks we install track
//! turn boundaries. An approval prompt can appear during a turn without
//! changing the reported status.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Value};

use crate::{resolve_on_path, AgentCommand, AgentKind, AgentRuntime, SignalKind, WaitFidelity};

const SHIM: &str = include_str!("../shims/codex-hook.mjs");
const SHIM_FILENAME: &str = "codex-hook.mjs";
/// The pre-hooks status shim. on_spawn strips its `notify` line from
/// `config.toml` so the two mechanisms don't both write `status.json`.
const LEGACY_NOTIFY_FILENAME: &str = "codex-notify.mjs";

/// The hook events we install. `UserPromptSubmit` is the turn-START edge the
/// old notify path never had; `Stop` is turn end. The shim maps them to
/// running / idle.
const HOOK_EVENTS: &[&str] = &["UserPromptSubmit", "Stop"];

/// The default launch command — THE one definition for this agent. The spawn
/// below and the settings UI (via [`crate::default_command_display`]) both
/// derive from these two consts.
pub(crate) const PROGRAM: &str = "codex";
pub(crate) const DEFAULT_ARGS: &[&str] = &[
    "--sandbox",
    "workspace-write",
    "--ask-for-approval",
    "on-request",
];
/// The no-prompt launch of an `unattended` factory stage, in place of
/// [`DEFAULT_ARGS`]: the same sandbox, and no approval prompts. Writes stay
/// in the worktree, and network access keeps Codex's own default.
pub(crate) const UNATTENDED_ARGS: Option<&[&str]> = Some(&[
    "--sandbox",
    "workspace-write",
    "--ask-for-approval",
    "never",
]);
const NO_DAEMON: &str = "--no-daemon";

/// The `-c` override that makes the git paths a commit writes writable
/// roots of Codex's workspace-write sandbox, which keeps every `.git`
/// read-only. Checked with `codex sandbox` on 0.172.0, a linked worktree
/// commits with exactly these: its own git dir (`--absolute-git-dir`: index,
/// HEAD) and the common dir's (`--git-common-dir`) `objects`, `refs` and
/// `logs`; each one left out fails the commit. The common dir's `hooks` and
/// `config` stay read-only. A main checkout keeps its index and HEAD in the
/// git dir itself, so that is its one root.
pub(crate) fn writable_roots_args(git_dir: &Path, common_dir: &Path) -> Vec<String> {
    let mut dirs = vec![git_dir.to_path_buf()];
    if git_dir != common_dir {
        dirs.extend(["objects", "refs", "logs"].map(|sub| common_dir.join(sub)));
    }
    let roots: Vec<String> = dirs
        .iter()
        .map(|dir| crate::task_context::toml_basic_string(&dir.to_string_lossy()))
        .collect();
    vec![
        "-c".to_string(),
        format!(
            "sandbox_workspace_write.writable_roots=[{}]",
            roots.join(", ")
        ),
    ]
}

pub struct CodexRuntime {
    state_dir: PathBuf,
}

impl CodexRuntime {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        CodexRuntime {
            state_dir: state_dir.into(),
        }
    }

    pub fn shim_path(&self) -> PathBuf {
        self.state_dir.join("shims").join(SHIM_FILENAME)
    }

    pub fn materialize_shim(&self) -> io::Result<PathBuf> {
        crate::install_remote_tab_helper(&self.state_dir)?;
        let path = self.shim_path();
        crate::install_shim(&path, SHIM)?;
        Ok(path)
    }

    /// Where codex reads its global config: `$CODEX_HOME`, else `~/.codex`.
    /// Both `config.toml` and `hooks.json` live here. Overridable for tests via
    /// `HARNESS_CODEX_HOME`.
    fn codex_home(&self) -> PathBuf {
        if let Some(test) = std::env::var_os("HARNESS_CODEX_HOME") {
            return PathBuf::from(test);
        }
        if let Some(home) = std::env::var_os("CODEX_HOME") {
            return PathBuf::from(home);
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(".codex")
    }

    /// The shell command codex runs for the hook: [`crate::node_command`],
    /// which single-quotes the shim path (so `$`, backquotes and spaces in
    /// `$HOME` stay part of it) and, on Windows, writes `node "C:/…"`.
    fn hook_command(shim: &Path) -> String {
        crate::node_command(shim)
    }

    fn install_hook(&self, shim: &Path) -> io::Result<()> {
        install_status_hooks(
            &self.codex_home(),
            &[&shim.display().to_string()],
            &Self::hook_command(shim),
        )
    }

    /// Best-effort removal of the pre-hooks `notify` line from `config.toml`,
    /// so the old shim and the new hook don't both write `status.json`. Purely
    /// a migration cleanup: parse-guarded, removal-only, atomic, and it writes
    /// only when it actually changed something — and it never fails the spawn
    /// (an unparseable or unwritable config is left exactly as it was).
    fn remove_legacy_notify(&self) {
        let marker = self
            .state_dir
            .join("shims")
            .join(LEGACY_NOTIFY_FILENAME)
            .display()
            .to_string();
        remove_legacy_notify_in(&self.codex_home().join("config.toml"), &marker);
    }
}

/// [`CodexRuntime::remove_legacy_notify`] on the config at `path`, for a
/// shim path `marker`.
fn remove_legacy_notify_in(path: &Path, marker: &str) {
    {
        let Ok(existing) = fs::read_to_string(path) else {
            return;
        };
        let Ok(mut doc) = existing.parse::<toml_edit::DocumentMut>() else {
            return;
        };
        let marker = marker.to_string();

        let mut changed = false;
        // The root `notify` we used to write, plus any stray copies the old
        // line-append bug left inside nested tables.
        if doc
            .get("notify")
            .map(|v| crate::mentions(&v.to_string(), &marker))
            .unwrap_or(false)
        {
            doc.remove("notify");
            changed = true;
        }
        changed |= remove_stray_notify(doc.as_table_mut(), &marker);

        if changed {
            // Best effort: a config that can't be written stays as it was.
            let _ = crate::replace_user_config(path, &doc.to_string());
        }
    }
}

/// Remove `notify` keys referencing `marker` from every NESTED table (not the
/// root — the caller handles that). Returns whether anything was removed.
/// Cleans up configs the pre-`toml_edit` line-append bug damaged.
fn remove_stray_notify(table: &mut toml_edit::Table, marker: &str) -> bool {
    let mut changed = false;
    let keys: Vec<String> = table.iter().map(|(k, _)| k.to_string()).collect();
    for key in keys {
        if let Some(child) = table.get_mut(&key).and_then(|i| i.as_table_mut()) {
            if child
                .get("notify")
                .map(|v| crate::mentions(&v.to_string(), marker))
                .unwrap_or(false)
            {
                child.remove("notify");
                changed = true;
            }
            changed |= remove_stray_notify(child, marker);
        }
    }
    changed
}

/// Merge status hooks without changing the positions Codex uses to track trust.
pub(crate) fn install_status_hooks(dir: &Path, markers: &[&str], command: &str) -> io::Result<()> {
    crate::update_agent_hooks(dir, crate::HooksFileAt::UserConfig, |root| {
        for event in HOOK_EVENTS {
            ensure_hook(root, event, markers, command)?;
        }
        Ok(())
    })
}

/// Update our first existing command at its current index and remove duplicates.
/// An entry is ours when its command mentions any of `markers`. A `hooks`
/// value (or an event's list) of another shape is the user's: an error, and
/// the file is left as it was.
fn ensure_hook(root: &mut Value, event: &str, markers: &[&str], command: &str) -> io::Result<()> {
    let malformed = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    let hooks = root
        .as_object_mut()
        .expect("caller verified root is an object")
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| malformed("Codex hooks must be an object".into()))?;
    let arr = hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| malformed(format!("Codex {event} hooks must be an array")))?;
    let mut found = false;
    arr.retain_mut(|group| {
        let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        let was_empty = handlers.is_empty();
        handlers.retain_mut(|handler| {
            let belongs_to_us = handler["command"]
                .as_str()
                .is_some_and(|cmd| markers.iter().any(|m| crate::mentions_shim(cmd, m)));
            if !belongs_to_us {
                return true;
            }
            if found {
                return false;
            }
            found = true;
            handler["command"] = json!(command);
            true
        });
        was_empty || !handlers.is_empty()
    });
    if !found {
        arr.push(json!({ "hooks": [ { "type": "command", "command": command } ] }));
    }
    Ok(())
}

/// What can run `program` directly for a probe. npm installs Codex on
/// Windows as an extensionless sh script (what Git Bash launches) beside
/// `codex.cmd`; Windows can't execute the script itself, so the probe uses
/// the launcher next to it. Elsewhere, and for anything else, `program`.
/// The Codex CLI itself, not an override: `codex`, or on Windows the
/// native `codex.exe` or npm's `codex.cmd` (any case).
fn is_codex_program(program: &Path) -> bool {
    if program.file_name() == Some(PROGRAM.as_ref()) {
        return true;
    }
    let named = |s: Option<&std::ffi::OsStr>, want: &[&str]| {
        s.and_then(|s| s.to_str())
            .is_some_and(|s| want.iter().any(|w| s.eq_ignore_ascii_case(w)))
    };
    named(program.file_stem(), &[PROGRAM]) && named(program.extension(), &["exe", "cmd"])
}

fn probe_program(program: &Path) -> PathBuf {
    os_compat::Os::CURRENT.direct_launcher(program)
}

impl AgentRuntime for CodexRuntime {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn fidelity(&self) -> WaitFidelity {
        // Trusted turn hooks report running and idle. PermissionRequest runs
        // before approval routing and does not prove that a user prompt opened,
        // so the adapter does not send a waiting notification from it.
        WaitFidelity::BestEffort
    }

    fn signal_kind(&self) -> SignalKind {
        // The hook writes the shared `.harness/status.json`, same as pi and
        // Claude Code — consumed by StatusFileSource, not a codex-specific path.
        SignalKind::StatusFile
    }

    fn ignored_paths(&self) -> &'static [&'static str] {
        &[".harness/", ".codex/"]
    }

    fn on_spawn(&self, _worktree_root: &Path) -> io::Result<()> {
        let shim = self.materialize_shim()?;
        // Codex reads ONE global config dir: $CODEX_HOME (default ~/.codex).
        // The status hook goes in hooks.json there; the migration below strips
        // the `notify` line the old mechanism left in config.toml.
        self.install_hook(&shim)?;
        self.remove_legacy_notify();
        Ok(())
    }

    fn command(&self, _worktree_root: &Path) -> Option<AgentCommand> {
        Some(AgentCommand {
            program: resolve_on_path(PROGRAM)?,
            args: DEFAULT_ARGS.iter().map(|s| s.to_string()).collect(),
            // The global status hook only writes when it inherits this marker
            // from a harness-spawned Codex process.
            env: vec![("HARNESS_MANAGED".to_string(), "1".to_string())],
            label: PROGRAM.to_string(),
        })
    }

    fn prepare_launch(&self, mut command: AgentCommand) -> AgentCommand {
        // A shared Codex server runs hooks with its own environment, which
        // lacks this terminal's HARNESS_MANAGED and HARNESS_REMOTE_SESSION.
        // Keep the server local to the CLI so both reach the hooks. Older CLI
        // releases reject the flag. Shell-based command overrides own their
        // arguments and are passed through by the caller.
        if is_codex_program(&command.program)
            && !command.args.iter().any(|arg| arg == NO_DAEMON)
            && os_compat::process::command(probe_program(&command.program))
                .args([NO_DAEMON, "--version"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        {
            command.args.push(NO_DAEMON.into());
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::is_codex_program;
    use std::path::Path;

    #[cfg(unix)]
    mod config_writes {
        use super::super::{install_status_hooks, remove_legacy_notify_in, HOOK_EVENTS};
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::path::Path;

        const SHIM: &str = "/state/shims/codex-hook.mjs";

        fn mode(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        #[test]
        fn a_malformed_hooks_value_is_an_error_and_the_file_is_left_as_it_was() {
            let event = HOOK_EVENTS[0];
            for text in [
                r#"{"hooks": "mine"}"#.to_string(),
                format!(r#"{{"hooks": {{"{event}": {{"mine": true}}}}}}"#),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let file = tmp.path().join("hooks.json");
                fs::write(&file, &text).unwrap();
                let command = format!("node '{SHIM}'");
                assert!(install_status_hooks(tmp.path(), &[SHIM], &command).is_err(), "{text}");
                assert_eq!(fs::read_to_string(&file).unwrap(), text);
            }
        }

        #[test]
        fn a_linked_hooks_file_stays_linked_and_keeps_its_mode() {
            let tmp = tempfile::tempdir().unwrap();
            let real = tmp.path().join("dotfiles").join("hooks.json");
            fs::create_dir_all(real.parent().unwrap()).unwrap();
            fs::write(&real, "{\n  \"mine\": 1\n}\n").unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
            let home = tmp.path().join("codex");
            fs::create_dir_all(&home).unwrap();
            symlink(&real, home.join("hooks.json")).unwrap();
            install_status_hooks(&home, &[SHIM], &format!("node '{SHIM}'")).unwrap();
            let link = home.join("hooks.json");
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            let text = fs::read_to_string(&real).unwrap();
            assert!(text.contains(SHIM) && text.contains("\"mine\""), "{text}");
            assert_eq!(mode(&real), 0o640);
        }

        #[test]
        fn a_linked_config_keeps_its_link_and_mode_when_the_old_notify_goes() {
            let tmp = tempfile::tempdir().unwrap();
            let marker = "/state/shims/codex-notify.mjs";
            let real = tmp.path().join("dotfiles").join("config.toml");
            fs::create_dir_all(real.parent().unwrap()).unwrap();
            fs::write(&real, format!("model = \"x\"\nnotify = [\"node\", \"{marker}\"]\n")).unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
            let link = tmp.path().join("config.toml");
            symlink(&real, &link).unwrap();
            remove_legacy_notify_in(&link, marker);
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            let text = fs::read_to_string(&real).unwrap();
            assert!(!text.contains("notify") && text.contains("model"), "{text}");
            assert_eq!(mode(&real), 0o600);
        }
    }

    #[test]
    fn the_codex_cli_is_recognised_in_every_form_it_installs_as() {
        for program in [
            "/usr/local/bin/codex",
            // Forward slashes, which Windows also separates on, so the
            // test means the same on every OS.
            "C:/Users/me/AppData/Roaming/npm/codex",
            "C:/Users/me/AppData/Roaming/npm/codex.cmd",
            "C:/Tools/codex.exe",
            "C:/Tools/CODEX.EXE",
        ] {
            assert!(is_codex_program(Path::new(program)), "{program}");
        }
        for program in ["/usr/bin/codex-wrapper", "/bin/sh", "C:/Tools/codex.ps1", "codexx.exe"] {
            assert!(!is_codex_program(Path::new(program)), "{program}");
        }
    }
}
