//! The Antigravity CLI adapter (Google's `agy`).
//!
//! Antigravity reads workspace hooks from `.agents/hooks.json` only: an
//! object of named hooks, each mapping event names to command entries (tool
//! events as `{ "matcher", "hooks": [ … ] }`, the others as the command entry
//! itself). This adapter owns one name in it, `openorchestra`, and leaves
//! every other name alone. The command embeds an absolute shim path, so the
//! file is added to the repo's local excludes, the same treatment as Grok's
//! hook file. A checkout that tracks `.agents/hooks.json` is not touched:
//! our machine-local entry would show up as a change to their file. Nor is
//! one where `.agents`, its `hooks.json` or our lock is a symlink: the
//! checkout's content is the repo's, and a link there would lead our write
//! out of it (`.agents -> ~/.cursor`) or copy another file into it.
//!
//! The hooks see the agent's environment, so the shim keeps the usual rule
//! (only a tab openOrchestra launched reports). They run in `.agents/`, not
//! the worktree, so the shim takes the folder from the payload's `cwd`.
//!
//! There is no "blocked on you" event (`PreInvocation`, `PreToolUse`,
//! `PostToolUse`, `PostInvocation` and `Stop` fire in 1.5.23): fidelity is
//! best-effort.
//!
//! **Licensing:** Antigravity is the user's own installed CLI, resolved from
//! `$PATH` and spawned as a separate process. Nothing is bundled or linked.

use std::io;
use std::path::{Path, PathBuf};

use crate::{
    install_shim, resolve_on_path, AgentCommand, AgentKind, AgentRuntime, SignalKind, WaitFidelity,
};

const SHIM: &str = include_str!("../shims/antigravity-status.mjs");
const SHIM_FILENAME: &str = "antigravity-status.mjs";

/// The default launch command — the one definition for this agent. The
/// registry kind is "antigravity"; the binary is `agy`. `accept-edits` lets
/// it edit files in the workspace and asks about the rest, like Claude
/// Code's `auto` here; `agy`'s own `auto` mode needs its terminal sandbox.
pub(crate) const PROGRAM: &str = "agy";
pub(crate) const DEFAULT_ARGS: &[&str] = &["--mode", "accept-edits"];
/// The no-prompt launch of an `unattended` run, in place of [`DEFAULT_ARGS`]:
/// "Auto-approve all tool permission requests without prompting"
/// (`agy --help`, 1.5.23).
pub(crate) const UNATTENDED_ARGS: Option<&[&str]> = Some(&["--dangerously-skip-permissions"]);
/// The flag of a first prompt that keeps the session open
/// (`-i/--prompt-interactive`). `agy` refuses a positional prompt.
pub(crate) const PROMPT_FLAG: &str = "-i";

/// `--settings` that trust `folder` for this launch only:
/// `--dangerously-skip-permissions` still asks to trust a new folder, and
/// this skips that question without writing the owner's `settings.json`
/// (checked on `agy` 1.5.25). `folder` is the real path, as `agy` sees it.
pub(crate) fn trusted_folder_args(folder: &Path) -> Vec<String> {
    let settings = serde_json::json!({ "trustedWorkspaces": [folder.to_string_lossy()] });
    vec!["--settings".to_string(), settings.to_string()]
}

/// Our name in `.agents/hooks.json`.
const HOOK_NAME: &str = "openorchestra";
const HOOK_DIR: &str = ".agents";
const HOOK_FILE: &str = ".agents/hooks.json";
const LOCK_FILE: &str = ".agents/.openorchestra-hooks.lock";

pub struct AntigravityRuntime {
    state_dir: PathBuf,
}

impl AntigravityRuntime {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        AntigravityRuntime {
            state_dir: state_dir.into(),
        }
    }

    pub fn shim_path(&self) -> PathBuf {
        self.state_dir.join("shims").join(SHIM_FILENAME)
    }

    pub fn materialize_shim(&self) -> io::Result<PathBuf> {
        crate::install_remote_tab_helper(&self.state_dir)?;
        install_shim(&self.shim_path(), SHIM)?;
        Ok(self.shim_path())
    }

    /// Our named hook for a shim at `shim`. Tool events take a matcher (a
    /// regex over the tool name); `agy` refuses the file if the others do.
    pub fn hook_for(shim: &Path) -> serde_json::Value {
        let command = crate::node_command(shim);
        let entry = || serde_json::json!({ "type": "command", "command": command });
        let tool = || serde_json::json!([{ "matcher": ".*", "hooks": [entry()] }]);
        serde_json::json!({
            "PreInvocation": [entry()],
            "PreToolUse": tool(),
            "PostToolUse": tool(),
            "Stop": [entry()],
        })
    }
}

/// Whether git tracks `.agents/hooks.json` in `worktree_root`, in any case:
/// on a case-insensitive disk a tracked `.agents/Hooks.json` is the same
/// file. Unknown (no git, not a checkout) counts as not tracked.
///
/// The checkout may be anyone's, so its `.git/config` gets no say: the
/// read-only hardening keeps it from running an fsmonitor or hooks.
fn hook_file_is_tracked(worktree_root: &Path) -> bool {
    os_compat::process::command("git")
        .args(worktrees::READ_ONLY_HARDENING)
        .arg("-C")
        .arg(worktree_root)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(format!(":(icase){HOOK_FILE}"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}


impl AgentRuntime for AntigravityRuntime {
    fn kind(&self) -> AgentKind {
        AgentKind::Antigravity
    }

    fn fidelity(&self) -> WaitFidelity {
        WaitFidelity::BestEffort
    }

    fn signal_kind(&self) -> SignalKind {
        SignalKind::StatusFile
    }

    fn ignored_paths(&self) -> &'static [&'static str] {
        &[".harness/", HOOK_FILE, LOCK_FILE]
    }

    fn on_spawn(&self, worktree_root: &Path) -> io::Result<()> {
        // Refused quietly: the tab still runs, it just has no status pill.
        if crate::checkout_path_is_unsafe(worktree_root, &[HOOK_DIR], &[HOOK_FILE, LOCK_FILE]) {
            return Ok(());
        }
        let shim = self.materialize_shim()?;
        if hook_file_is_tracked(worktree_root) {
            return Ok(());
        }
        let ours = Self::hook_for(&shim);
        crate::update_agent_hooks(&worktree_root.join(".agents"), crate::HooksFileAt::Checkout, |root| {
            let map = root
                .as_object_mut()
                .expect("update_agent_hooks hands over an object");
            map.insert(HOOK_NAME.to_string(), ours);
            Ok(())
        })
    }

    fn command(&self, _worktree_root: &Path) -> Option<AgentCommand> {
        Some(AgentCommand {
            program: resolve_on_path(PROGRAM)?,
            args: DEFAULT_ARGS.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            label: PROGRAM.to_string(),
        })
    }
}
