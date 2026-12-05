//! The Kimi adapter (§4.5, roadmap A4) — the terminal-only honest-degradation
//! case (its best-effort sibling is [`crate::CodexRuntime`]).
//!
//! It exists to prove that "terminal-only" is a *supported first-class
//! outcome*, not a failure (R11). The agent runs fully in the embedded
//! terminal; the TUI exposes no hook at all, so the adapter offers no signal
//! and raises no notification. `kimi acp` speaks the Agent Client Protocol
//! (including permission requests) and is the structured upgrade path when
//! the TUI is not required.

use std::io;
use std::path::Path;

use crate::{resolve_on_path, AgentCommand, AgentKind, AgentRuntime, SignalKind, WaitFidelity};

/// The default launch command — THE one definition for this agent. The spawn
/// below and the settings UI (via [`crate::default_command_display`]) both
/// derive from these two consts.
pub(crate) const PROGRAM: &str = "kimi";
pub(crate) const DEFAULT_ARGS: &[&str] = &[];
/// The no-prompt launch of an `unattended` run: `--auto` starts in Never Ask
/// mode (`kimi --help`, 2.7.2).
pub(crate) const UNATTENDED_ARGS: Option<&[&str]> = Some(&["--auto"]);

/// Set to `1`, Kimi trusts its project for that launch only and writes
/// nothing (`KIMI_CODE_TRUST_WORKSPACE`, Kimi 2.9.0). An older Kimi ignores
/// it and reads its trust store instead ([`trust_file_name`]).
pub(crate) const TRUST_ENV: &str = "KIMI_CODE_TRUST_WORKSPACE";

/// Kimi's data folder when set, else `~/.kimi-code`.
pub const HOME_ENV: &str = "KIMI_CODE_HOME";

/// What Kimi shows while it asks whether to trust a folder: its title in
/// 2.7.2 ("Trust this folder?") and in 2.9.0 ("Trust this project?"), and
/// the 2.9.0 menu's answer. Typing into that menu would answer it.
const TRUST_QUESTION: &[&str] = &["Trust this folder?", "Trust this project?", "Trust and continue"];

/// Whether `screen`, a capture of Kimi's pane, shows it asking to trust
/// its folder: a typed turn waits until it no longer does.
pub fn asks_to_trust(screen: &str) -> bool {
    TRUST_QUESTION.iter().any(|q| screen.contains(q))
}

/// The name of the file in Kimi's `workspace-trust/` store that trusts
/// `folder` (its real path): `wd_<slug of its name>_<first 12 hex of the
/// sha256 of the path>`, as Kimi's own `encodeWorkDirKey` names it. A
/// Windows-shaped path is keyed with `/` and in lower case.
///
/// Kimi 2.9.0 keys a linked worktree by its main checkout, not by the
/// worktree's own folder, so for a factory worktree this file trusts
/// nothing there; [`TRUST_ENV`] does.
pub fn trust_file_name(folder: &str) -> String {
    use sha2::{Digest, Sha256};
    let slashed = folder.replace('\\', "/");
    let trimmed = slashed.trim_end_matches('/');
    let windows = {
        let b = trimmed.as_bytes();
        (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
            || trimmed.starts_with("//")
    };
    let normalized = if windows { trimmed.to_lowercase() } else { trimmed.to_string() };
    let name = normalized.rsplit('/').next().unwrap_or(&normalized);
    let hash = Sha256::digest(normalized.as_bytes());
    let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("wd_{}_{hex}", slug(name))
}

/// Kimi's `slugifyWorkDirName`: lower case, each run of characters other
/// than `a-z`, `0-9`, `.`, `_` and `-` made one `-`, dashes trimmed, at
/// most 40 characters; `workspace` when nothing is left (or `.`, `..`).
fn slug(name: &str) -> String {
    const MAX: usize = 40;
    let mut out = String::new();
    let mut in_run = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    // Every char left is ASCII, so a byte cut is a char cut.
    let trimmed = out.trim_matches('-');
    let cut = trimmed[..trimmed.len().min(MAX)].trim_matches('-');
    match cut {
        "" | "." | ".." => "workspace".to_string(),
        slug => slug.to_string(),
    }
}

/// Kimi: runs in the terminal, offers no signal from the TUI.
///
/// A distinct type rather than a reuse of `TerminalOnlyRuntime` so that the
/// ACP upgrade path (`kimi acp`) has somewhere to land.
pub struct KimiRuntime;

impl AgentRuntime for KimiRuntime {
    fn kind(&self) -> AgentKind {
        AgentKind::Kimi
    }

    fn fidelity(&self) -> WaitFidelity {
        WaitFidelity::TerminalOnly
    }

    fn signal_kind(&self) -> SignalKind {
        // `kimi acp` would make this SignalKind::Acp; the TUI has nothing.
        SignalKind::None
    }

    fn on_spawn(&self, _worktree_root: &Path) -> io::Result<()> {
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    // Names Kimi 2.9.0 wrote itself, in scratch folders (`root` is the path).
    #[test]
    fn trust_file_names_match_the_ones_kimi_writes() {
        let base = "/private/tmp/claude-501/s/418181757704/scratchpad/kprobe";
        assert_eq!(trust_file_name(&format!("{base}/main")), "wd_main_b29addc3c35b");
        // A space and the other odd characters become one `-`; a dot stays;
        // upper case goes lower.
        assert_eq!(
            trust_file_name(&format!("{base}/\u{dc}n\u{ef} @+Repo.V2 x")),
            "wd_n-repo.v2-x_b95b0d970bcd"
        );
        // A trailing slash is not part of the key.
        assert_eq!(trust_file_name(&format!("{base}/main/")), "wd_main_b29addc3c35b");
    }

    #[test]
    fn slugs_follow_kimis_rule() {
        assert_eq!(slug("my repo.v2"), "my-repo.v2");
        assert_eq!(slug("a -b"), "a--b");
        assert_eq!(slug("--x--"), "x");
        assert_eq!(slug("caf\u{e9}"), "caf");
        assert_eq!(slug(&"a".repeat(45)), "a".repeat(40));
        assert_eq!(slug(&format!("{}-b", "a".repeat(39))), "a".repeat(39));
        for empty in ["", ".", "..", "\u{e9}\u{e9}"] {
            assert_eq!(slug(empty), "workspace", "{empty:?}");
        }
    }

    #[test]
    fn a_windows_path_is_keyed_lower_case_with_slashes() {
        assert_eq!(
            trust_file_name("C:\\Users\\Me\\Repo"),
            trust_file_name("c:/users/me/repo")
        );
        assert!(trust_file_name("C:\\Users\\Me\\Repo").starts_with("wd_repo_"));
    }

    #[test]
    fn the_trust_question_is_seen_in_either_version() {
        // Kimi 2.9.0's pane, captured under tmux.
        let asking = "  Trust this project?\n  \u{2191}\u{2193} navigate \u{b7} Enter select \u{b7} Esc exit\n   \u{276f} Trust and continue\n     Exit\n";
        assert!(asks_to_trust(asking));
        // Kimi 2.7.2's title.
        assert!(asks_to_trust("  Trust this folder?\n"));
        let ready = " \u{2502}  Directory: /x/My Repo.v2\n \u{2502} >\n Never Ask  kimi  \u{2026}/My Repo.v2\n";
        assert!(!asks_to_trust(ready));
    }
}
