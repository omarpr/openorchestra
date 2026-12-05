//! Inject harness task context into an agent launch command without writing
//! into the project worktree.
//!
//! Multi-member sibling paths live under `~/.openorchestra/tasks/<slug>/`.
//! Each adapter that supports a system-prompt / developer-instructions flag
//! gets that file wired in; Cursor / OpenCode / custom agents get a positional
//! initial prompt that inlines the same text.

use std::fs;
use std::path::Path;

use crate::{AgentCommand, AgentKind};

/// Env var pointing at the harness-owned context file (absolute path).
pub const HARNESS_TASK_CONTEXT: &str = "HARNESS_TASK_CONTEXT";

/// How [`task_context_prompt`] starts, so a continue can tell it apart.
pub(crate) const TASK_CONTEXT_HEADER: &str = "OpenOrchestra task context (read and follow):";

/// Build the user-facing prompt that forces the agent to load task context.
pub fn task_context_prompt(contents: &str) -> String {
    format!("{TASK_CONTEXT_HEADER}\n\n{contents}")
}

/// Whether `kind` takes the task context as extra system-prompt or developer
/// instructions (see [`apply_task_context`]), rather than as the first
/// message of its session. Only these hear about `oo` in a plain
/// single-repo task: for the others the context would open the session
/// with a turn the user didn't ask for.
pub fn takes_system_prompt(kind: &AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::ClaudeCode | AgentKind::Codex | AgentKind::Pi | AgentKind::Grok
    )
}

/// Whether `kind` hears the task context only in its session's first turn:
/// [`apply_task_context`] opens its session on the context as its first
/// prompt (it has no system-prompt flag), or (Kimi) gives it no flag at all.
/// A launch that has a first turn of its own (a factory stage) then gives it
/// only [`set_task_context_env`], and points at the file in that turn: a CLI
/// takes one opening prompt.
pub fn context_rides_opener(kind: &AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::Antigravity
            | AgentKind::Muse
            | AgentKind::OpenCode
            | AgentKind::Kimi
            | AgentKind::Other(_)
    )
}

/// Point [`HARNESS_TASK_CONTEXT`] in `cmd.env` at `context_path`, replacing
/// any earlier value.
pub fn set_task_context_env(cmd: &mut AgentCommand, context_path: &Path) {
    cmd.env.retain(|(k, _)| k != HARNESS_TASK_CONTEXT);
    cmd.env.push((
        HARNESS_TASK_CONTEXT.to_string(),
        context_path.to_string_lossy().into_owned(),
    ));
}

/// Append task-context injection to a structured [`AgentCommand`].
///
/// Always sets [`HARNESS_TASK_CONTEXT`] in `cmd.env`. Adapter-specific args
/// follow what each CLI actually supports for extra instructions.
pub fn apply_task_context(cmd: &mut AgentCommand, kind: &AgentKind, context_path: &Path) {
    let path_str = context_path.to_string_lossy().into_owned();
    set_task_context_env(cmd, context_path);

    let contents = match fs::read_to_string(context_path) {
        Ok(c) if !c.trim().is_empty() => c,
        _ => return,
    };
    let prompt = task_context_prompt(&contents);

    match kind {
        AgentKind::ClaudeCode => {
            cmd.args.push("--append-system-prompt-file".to_string());
            cmd.args.push(path_str);
        }
        AgentKind::Pi => {
            // Pi accepts a file path or literal text; prefer the path so argv
            // stays short and the file remains the source of truth.
            cmd.args.push("--append-system-prompt".to_string());
            cmd.args.push(path_str);
        }
        AgentKind::Codex => {
            // Point Codex at the file via developer_instructions rather than
            // embedding a multi-line string in `-c` (escaping is fragile).
            cmd.args.push("-c".to_string());
            cmd.args.push(format!(
                "developer_instructions={}",
                toml_basic_string(&format!(
                    "Read and follow the openOrchestra task context file at {path_str}"
                ))
            ));
        }
        // Kimi has no system-prompt flag (2.7.2 refuses `--system-prompt`)
        // and its TUI takes no opening prompt: the env alone names the file.
        AgentKind::Kimi => {}
        AgentKind::Grok => {
            // `--rules` appends the text to Grok's system prompt.
            cmd.args.push("--rules".to_string());
            cmd.args.push(prompt);
        }
        // No system-prompt flag in `agy` 1.5.23: the context opens the
        // session as its first prompt (`-i` keeps it interactive).
        AgentKind::Antigravity => {
            cmd.args.push(crate::antigravity::PROMPT_FLAG.to_string());
            cmd.args.push(prompt);
        }
        // Muse 1.4.25 has no system-prompt flag either; its first prompt
        // is positional (`muse [OPTIONS] [PROMPT]`).
        AgentKind::Muse => {
            cmd.args.push(prompt);
        }
        // OpenCode has no dedicated append flag; Other covers cursor-agent etc.
        // when launched via the structured adapter path (no prefs override).
        AgentKind::OpenCode | AgentKind::Other(_) => {
            cmd.args.push(prompt);
        }
    }
}

/// Augment a prefs command-override shell line so Cursor / custom agents still
/// receive the context as a positional prompt (their CLIs lack append flags).
///
/// `base_cmd` is the user's typed override (e.g. `cursor-agent`). The result
/// relies on the shell expanding `$(cat …)` after `HARNESS_TASK_CONTEXT` is
/// already in the pane environment — but we embed the absolute path directly
/// so the expansion does not depend on env timing inside `$SHELL -lc`.
pub fn shell_command_with_task_context(base_cmd: &str, context_path: &Path) -> String {
    let path = context_path.to_string_lossy();
    let quoted_path = shell_single_quote(&path);
    format!(
        r#"{base} "OpenOrchestra task context (read and follow): $(cat {quoted_path})""#,
        base = base_cmd.trim_end(),
        quoted_path = quoted_path,
    )
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// TOML basic string literal suitable for `codex -c key=<value>`.
pub(crate) fn toml_basic_string(s: &str) -> String {
    let mut out = String::from('"');
    for ch in s.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            // TOML allows no other control character raw in a basic string.
            c if c.is_ascii_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn toml_basic_strings_escape_every_control_character() {
        assert_eq!(toml_basic_string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(toml_basic_string("\n\r\t"), r#""\n\r\t""#);
        assert_eq!(
            toml_basic_string("\u{0}\u{8}\u{1b}\u{1f}\u{7f}"),
            r#""\u0000\b\u001B\u001F\u007F""#
        );
        assert_eq!(toml_basic_string("\u{c}"), r#""\f""#);
        assert_eq!(toml_basic_string("café"), r#""café""#);
        // Each one parses back to what went in.
        for s in ["\u{0}x\u{1f}\u{7f}", "tab\there", "q\"\\"] {
            let doc: toml_edit::DocumentMut =
                format!("v = {}", toml_basic_string(s)).parse().unwrap();
            assert_eq!(doc["v"].as_str(), Some(s));
        }
    }

    fn empty_cmd() -> AgentCommand {
        AgentCommand {
            program: PathBuf::from("/usr/bin/claude"),
            args: vec!["--permission-mode".into(), "auto".into()],
            env: Vec::new(),
            label: "claude".into(),
        }
    }

    #[test]
    fn claude_gets_append_system_prompt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "# Task: t\nAlso:\n- api: `/wt/api`\n").unwrap();
        let mut cmd = empty_cmd();
        apply_task_context(&mut cmd, &AgentKind::ClaudeCode, &path);
        assert!(cmd
            .args
            .windows(2)
            .any(|w| { w[0] == "--append-system-prompt-file" && w[1] == path.to_string_lossy() }));
        assert!(cmd
            .env
            .iter()
            .any(|(k, v)| k == HARNESS_TASK_CONTEXT && v == &path.to_string_lossy()));
    }

    #[test]
    fn pi_gets_append_system_prompt_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "siblings\n").unwrap();
        let mut cmd = empty_cmd();
        apply_task_context(&mut cmd, &AgentKind::Pi, &path);
        assert!(cmd
            .args
            .windows(2)
            .any(|w| { w[0] == "--append-system-prompt" && w[1] == path.to_string_lossy() }));
    }

    #[test]
    fn cursor_like_other_gets_positional_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\nAlso:\n- api: `/x`\n").unwrap();
        let mut cmd = AgentCommand {
            program: PathBuf::from("cursor-agent"),
            args: Vec::new(),
            env: Vec::new(),
            label: "cursor-agent".into(),
        };
        apply_task_context(&mut cmd, &AgentKind::Other("cursor-agent".into()), &path);
        assert_eq!(cmd.args.len(), 1);
        assert!(cmd.args[0].contains("OpenOrchestra task context"));
        assert!(cmd.args[0].contains("Home (cwd): jam"));
    }

    #[test]
    fn shell_override_appends_cat_prompt() {
        let s = shell_command_with_task_context(
            "cursor-agent",
            Path::new("/tmp/tasks/auth/agent-context.md"),
        );
        assert!(s.starts_with("cursor-agent \"OpenOrchestra task context"));
        assert!(s.contains("$(cat '/tmp/tasks/auth/agent-context.md')"));
    }

    #[test]
    fn codex_gets_developer_instructions_pointing_at_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Also:\n- api: `/wt`\n").unwrap();
        let mut cmd = empty_cmd();
        apply_task_context(&mut cmd, &AgentKind::Codex, &path);
        // The value is a TOML string: a Windows path's `\` arrive doubled.
        let in_toml = path.to_string_lossy().replace('\\', "\\\\");
        assert!(cmd.args.windows(2).any(|w| {
            w[0] == "-c"
                && w[1].starts_with("developer_instructions=")
                && w[1].contains(&in_toml)
        }));
    }

    // Kimi refuses `--system-prompt` ("error: unknown option"), so a Kimi
    // tab in a task with a context file failed to launch.
    #[test]
    fn kimi_gets_only_the_env() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\n").unwrap();
        let mut cmd = empty_cmd();
        let before = cmd.args.clone();
        apply_task_context(&mut cmd, &AgentKind::Kimi, &path);
        assert_eq!(cmd.args, before);
        assert!(cmd
            .env
            .iter()
            .any(|(k, v)| k == HARNESS_TASK_CONTEXT && v == &path.to_string_lossy()));
    }

    #[test]
    fn grok_gets_rules_with_the_prompt_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\n").unwrap();
        let mut cmd = empty_cmd();
        apply_task_context(&mut cmd, &AgentKind::Grok, &path);
        assert!(cmd
            .args
            .windows(2)
            .any(|w| { w[0] == "--rules" && w[1].contains("Home (cwd): jam") }));
    }

    #[test]
    fn antigravity_opens_on_the_context_as_an_interactive_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\n").unwrap();
        let mut cmd = empty_cmd();
        let before = cmd.args.len();
        apply_task_context(&mut cmd, &AgentKind::Antigravity, &path);
        let added = &cmd.args[before..];
        assert_eq!(added.len(), 2);
        assert_eq!(added[0], "-i");
        assert!(added[1].starts_with(TASK_CONTEXT_HEADER));
        assert!(added[1].contains("Home (cwd): jam"));
    }

    #[test]
    fn muse_opens_on_the_context_as_its_positional_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\n").unwrap();
        let mut cmd = empty_cmd();
        let before = cmd.args.len();
        apply_task_context(&mut cmd, &AgentKind::Muse, &path);
        let added = &cmd.args[before..];
        assert_eq!(added.len(), 1);
        assert!(added[0].starts_with(TASK_CONTEXT_HEADER));
        assert!(added[0].contains("Home (cwd): jam"));
    }

    #[test]
    fn system_prompt_agents_are_the_ones_with_a_flag_for_it() {
        for kind in [
            AgentKind::ClaudeCode,
            AgentKind::Codex,
            AgentKind::Pi,
            AgentKind::Grok,
        ] {
            assert!(takes_system_prompt(&kind), "{kind}");
        }
        for kind in [
            AgentKind::Kimi,
            AgentKind::Antigravity,
            AgentKind::Muse,
            AgentKind::OpenCode,
            AgentKind::Other("cursor-agent".into()),
        ] {
            assert!(!takes_system_prompt(&kind), "{kind}");
        }
    }

    // The kinds whose context is an opening prompt are exactly the ones
    // `apply_task_context` gives a prompt-shaped arg, and Kimi, which it
    // gives no arg at all.
    #[test]
    fn context_rides_the_opener_of_the_agents_without_a_system_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "Home (cwd): jam\n").unwrap();
        for kind in [
            AgentKind::ClaudeCode,
            AgentKind::Codex,
            AgentKind::Pi,
            AgentKind::Kimi,
            AgentKind::Grok,
            AgentKind::Antigravity,
            AgentKind::Muse,
            AgentKind::OpenCode,
            AgentKind::Other("cursor-agent".into()),
        ] {
            let mut cmd = empty_cmd();
            let before = cmd.args.len();
            apply_task_context(&mut cmd, &kind, &path);
            let added = &cmd.args[before..];
            let opens_on_it = added.iter().any(|a| a.starts_with(TASK_CONTEXT_HEADER))
                && !takes_system_prompt(&kind);
            let no_flag = added.is_empty() && !takes_system_prompt(&kind);
            assert_eq!(no_flag, kind == AgentKind::Kimi, "{kind}");
            let opens_on_it = opens_on_it || no_flag;
            assert_eq!(context_rides_opener(&kind), opens_on_it, "{kind}");
        }
    }

    #[test]
    fn the_env_alone_names_the_file() {
        let mut cmd = empty_cmd();
        cmd.env.push((HARNESS_TASK_CONTEXT.into(), "/old".into()));
        let before = cmd.args.clone();
        set_task_context_env(&mut cmd, Path::new("/tasks/t/agent-context.md"));
        assert_eq!(cmd.args, before);
        assert_eq!(
            cmd.env,
            [(HARNESS_TASK_CONTEXT.to_string(), "/tasks/t/agent-context.md".to_string())]
        );
    }

    #[test]
    fn empty_context_file_still_sets_env_but_skips_args() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-context.md");
        fs::write(&path, "   \n").unwrap();
        let mut cmd = empty_cmd();
        let before = cmd.args.clone();
        apply_task_context(&mut cmd, &AgentKind::ClaudeCode, &path);
        assert_eq!(cmd.args, before);
        assert!(cmd.env.iter().any(|(k, _)| k == HARNESS_TASK_CONTEXT));
    }
}
