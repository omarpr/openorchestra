//! How to spawn a shell that behaves like a new terminal window.
//!
//! Opening Terminal.app gives you a shell that is both a **login** shell and an
//! **interactive** one, and that pair of adjectives is the whole story: zsh
//! reads `.zprofile` because it is a login shell and `.zshrc` *only* because it
//! is interactive. Everything this app used to spawn was non-interactive —
//! `sh -lc` for the agent inside tmux and for worktree hooks, `$SHELL -lc` for a
//! custom agent command — so `.zshrc` was never read, and the user's exports,
//! aliases and version-manager shims were missing from exactly the processes
//! they expected them in. The visible shell tabs looked fine, which is what made
//! it confusing: tmux runs its pane shell on a tty with no `-c`, so those *were*
//! interactive and did read `.zshrc`.
//!
//! Using `$SHELL` rather than `sh` matters for a second reason. `sh -lc` reads
//! `/etc/profile`, which on macOS runs `path_helper`; that rebuilds PATH with
//! the system directories first, pushing `/opt/homebrew/bin` and friends
//! *behind* `/usr/bin`. A pane could therefore resolve a different binary than
//! the user's own terminal does. A login+interactive `$SHELL` ends up with the
//! PATH the user actually sees, because their `.zprofile`/`.zshrc` run last.

/// The user's shell, or a POSIX fallback when `SHELL` says nothing useful.
fn shell_program() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string())
}

/// `program`'s file name, lowercased and without a Windows `.exe`: Git Bash
/// is `C:\Program Files\Git\bin\bash.exe`.
fn shell_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base.to_ascii_lowercase();
    match base.strip_suffix(".exe") {
        Some(stem) => stem.to_string(),
        None => base,
    }
}

/// Whether `program` is a bare POSIX shell that we should not ask for an
/// interactive session.
///
/// `-i` is what makes a shell read its rc file, but plain `sh`/`dash` have no
/// per-user rc worth reading and older `dash` rejects `-l` outright. Asking them
/// for a login+interactive session risks a shell that fails to start at all,
/// which is worse than one missing an rc file it never had.
fn is_bare_posix_sh(program: &str) -> bool {
    matches!(shell_name(program).as_str(), "sh" | "dash")
}

/// Which quoting rules the shell that parses a launch line follows.
///
/// A launch line carries text the app does not control (a task brief, a
/// helper's prompt, task context, env values), so each word has to come back
/// from the shell as exactly that text. The rules differ by shell, and a
/// shell whose rules the app doesn't know gets no such text on the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFamily {
    /// sh, dash, bash, zsh, ksh: POSIX single quotes, which have no escapes
    /// inside them.
    Posix,
    /// fish: single quotes in which `\'` and `\\` are escapes.
    Fish,
    /// Any other shell. Its quoting is not known, so words travel in
    /// [`LAUNCH_ARG_PREFIX`] variables instead (see [`launch_line`]).
    Unknown,
}

impl ShellFamily {
    /// The family of the shell at `program` (a path or a bare name).
    pub fn of(program: &str) -> Self {
        match shell_name(program).as_str() {
            "sh" | "ash" | "dash" | "bash" | "zsh" | "ksh" | "mksh" => ShellFamily::Posix,
            "fish" => ShellFamily::Fish,
            _ => ShellFamily::Unknown,
        }
    }

    /// `text` as one literal word for this family; `None` for
    /// [`ShellFamily::Unknown`].
    pub fn quote(self, text: &str) -> Option<String> {
        match self {
            ShellFamily::Posix => Some(posix_quote(text)),
            ShellFamily::Fish => Some(fish_quote(text)),
            ShellFamily::Unknown => None,
        }
    }
}

/// `text` as one POSIX shell word: single-quoted, each `'` written as `'\''`
/// (close, escaped quote, reopen).
pub fn posix_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `text` as one fish word: single-quoted, with `\` written `\\` and `'`
/// written `\'`, the only escapes fish reads inside single quotes. The
/// POSIX form would not do: fish reads its `\'` as an escaped quote.
pub fn fish_quote(text: &str) -> String {
    format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'"))
}

/// The login shell that runs launch lines: the user's `SHELL`, as
/// [`interactive_login_command`] starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginShell {
    program: String,
}

impl LoginShell {
    /// The user's shell, or `/bin/sh` when `SHELL` says nothing useful.
    pub fn current() -> Self {
        LoginShell {
            program: shell_program(),
        }
    }

    /// The shell at `program`.
    pub fn new(program: impl Into<String>) -> Self {
        LoginShell {
            program: program.into(),
        }
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    /// How this shell quotes, for the lines it is handed.
    pub fn family(&self) -> ShellFamily {
        ShellFamily::of(&self.program)
    }

    /// The `(program, args)` that runs `script` in this shell the way a new
    /// terminal window would (see [`interactive_login_command`]).
    pub fn interactive_command(&self, script: &str) -> (String, Vec<String>) {
        let flags = if is_bare_posix_sh(&self.program) {
            "-lc"
        } else {
            "-lic"
        };
        (
            self.program.clone(),
            vec![flags.to_string(), script.to_string()],
        )
    }
}

/// The `(program, args)` that runs `script` the way a new terminal window would.
///
/// `-l -i` (as one `-lic`, the form these shells accept): login so `.zprofile`
/// runs, interactive so `.zshrc` does. Callers pass a shell *line*, not an argv,
/// so anything the user could type — an alias, a shell function, a
/// version-manager shim — resolves the same way it would in their terminal.
pub fn interactive_login_command(script: &str) -> (String, Vec<String>) {
    LoginShell::current().interactive_command(script)
}

/// Prefix of the variables that carry a launch's words to a shell of
/// [`ShellFamily::Unknown`]: `HARNESS_ARG_0`, `HARNESS_ARG_1`, …
pub const LAUNCH_ARG_PREFIX: &str = "HARNESS_ARG_";

/// A launch line and the variables it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchLine {
    /// The line the login shell runs.
    pub script: String,
    /// `HARNESS_ARG_<n>` values the line refers to, for the environment of
    /// the shell that runs it. Empty unless the family is
    /// [`ShellFamily::Unknown`].
    pub env: Vec<(String, String)>,
}

/// Whether `key` can stand before `=` as a variable name in every shell.
fn is_env_name(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `word` needs no quoting in any shell: a program path such as
/// `/opt/homebrew/bin/claude`.
fn is_plain_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'))
}

/// `/bin/<name>` where it exists, so an alias or function of the user's by
/// that name is not what runs; otherwise (a system without `/bin/<name>`,
/// such as NixOS) `command <name>`, which skips aliases and functions in
/// POSIX shells and fish alike.
fn system_tool(name: &str) -> String {
    let fixed = format!("/bin/{name}");
    if std::path::Path::new(&fixed).is_file() {
        fixed
    } else {
        format!("command {name}")
    }
}

/// The line that runs `program` with `args`, `env` set for it alone, in a
/// shell of `family`.
///
/// For [`ShellFamily::Posix`] and [`ShellFamily::Fish`] env goes on as a
/// command prefix (`K='v' prog args`, which fish reads since 3.1), so these
/// values win over anything the user's rc files set, without leaking into a
/// shell started afterwards. Every word is quoted for the family. A
/// `HARNESS_OO_TOKEN_FILE` becomes `HARNESS_OO_TOKEN`, read from that file,
/// which the line then removes.
///
/// For [`ShellFamily::Unknown`] none of that text goes on the line: each env
/// value and argument is passed in a `HARNESS_ARG_<n>` variable
/// ([`LaunchLine::env`]) and the line names it as `"$HARNESS_ARG_<n>"`, with
/// env set through `env K="$HARNESS_ARG_<n>"`. The program stays on the line
/// (single-quoted) only when it is a plain path. A `HARNESS_OO_TOKEN_FILE`
/// is passed as it is: `oo` reads the file.
///
/// An env key that is not a variable name is left out.
pub fn launch_line(
    family: ShellFamily,
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> LaunchLine {
    let env = env.iter().filter(|(k, _)| is_env_name(k));
    let mut words: Vec<String> = Vec::new();
    let mut vars: Vec<(String, String)> = Vec::new();
    match family {
        ShellFamily::Posix | ShellFamily::Fish => {
            let quote = |text: &str| family.quote(text).expect("a known family quotes");
            for (k, v) in env {
                // The agent's `oo` credential: read into its environment and
                // the file removed, in one step of the line, so the file
                // lasts no longer than the launch.
                if k == "HARNESS_OO_TOKEN_FILE" {
                    let file = quote(v);
                    let (cat, rm) = (system_tool("cat"), system_tool("rm"));
                    let take = format!("{cat} -- {file} 2>/dev/null; {rm} -f -- {file}");
                    let read = match family {
                        ShellFamily::Fish => format!("({take})"),
                        _ => format!("\"$({take})\""),
                    };
                    words.push(format!("HARNESS_OO_TOKEN={read}"));
                    continue;
                }
                words.push(format!("{k}={}", quote(v)));
            }
            words.push(quote(program));
            words.extend(args.iter().map(|a| quote(a)));
        }
        ShellFamily::Unknown => {
            let mut pass = |value: &str| {
                let name = format!("{LAUNCH_ARG_PREFIX}{}", vars.len());
                let word = format!("\"${name}\"");
                vars.push((name, value.to_string()));
                word
            };
            let mut env = env.peekable();
            if env.peek().is_some() {
                words.push("env".to_string());
            }
            for (k, v) in env {
                words.push(format!("{k}={}", pass(v)));
            }
            if is_plain_word(program) {
                words.push(format!("'{program}'"));
            } else {
                words.push(pass(program));
            }
            for arg in args {
                words.push(pass(arg));
            }
        }
    }
    LaunchLine {
        script: words.join(" "),
        env: vars,
    }
}

/// [`launch_line`] plus the shell left behind when the program exits:
/// `exec "$SHELL" -li`, so a tmux session survives the agent quitting and
/// stays reattachable. `-i` is explicit because it is what makes zsh read
/// `.zshrc`: this shell does get a tty, but leaving that implicit is what hid
/// the missing-`.zshrc` bug everywhere else.
pub fn launch_script(
    family: ShellFamily,
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> LaunchLine {
    let mut line = launch_line(family, program, args, env);
    line.script.push_str("; exec \"$SHELL\" -li");
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialized because they all move the process-wide `SHELL`.
    fn with_shell<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os("SHELL");
        // SAFETY: the lock serializes these tests against each other, and
        // nothing else in this crate reads SHELL.
        unsafe {
            match value {
                Some(v) => std::env::set_var("SHELL", v),
                None => std::env::remove_var("SHELL"),
            }
        }
        let out = f();
        unsafe {
            match previous {
                Some(v) => std::env::set_var("SHELL", v),
                None => std::env::remove_var("SHELL"),
            }
        }
        out
    }

    #[test]
    fn collaboration_credentials_are_read_inside_the_agent_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent's identity");
        std::fs::write(&path, "example-secret").unwrap();
        for family in [ShellFamily::Posix, ShellFamily::Fish, ShellFamily::Unknown] {
            let line = launch_script(family, "agent", &[], &[("HARNESS_OO_TOKEN_FILE".into(), path.display().to_string())]);
            assert!(!line.script.contains("example-secret"));
            assert!(line.env.iter().all(|(_, v)| !v.contains("example-secret")));
        }
        #[cfg(unix)]
        {
            let line = launch_line(ShellFamily::Posix, "/usr/bin/printenv", &["HARNESS_OO_TOKEN".into()],
                &[("HARNESS_OO_TOKEN_FILE".into(), path.display().to_string())]);
            let result = std::process::Command::new("sh").args(["-c", &line.script]).output().unwrap();
            assert_eq!(result.stdout, b"example-secret\n");
        }
    }

    /// A tool not at `/bin/<name>` is still reached, by `command`.
    #[test]
    fn a_system_tool_missing_from_bin_falls_back_to_command() {
        assert_eq!(system_tool("oo-no-such-tool"), "command oo-no-such-tool");
        #[cfg(unix)]
        if std::path::Path::new("/bin/cat").is_file() {
            assert_eq!(system_tool("cat"), "/bin/cat");
        }
    }

    #[test]
    fn zsh_is_asked_for_a_login_and_interactive_session() {
        // The bug this module exists for: without `-i`, zsh skips `.zshrc`, so
        // the user's exports and aliases are missing from the spawned process.
        let (program, args) = with_shell(Some("/bin/zsh"), || {
            interactive_login_command("claude --resume")
        });
        assert_eq!(program, "/bin/zsh");
        assert_eq!(args, vec!["-lic", "claude --resume"]);
    }

    #[test]
    fn the_users_own_shell_is_used_not_sh() {
        // `sh -lc` reads /etc/profile, whose path_helper reorders PATH so
        // Homebrew lands behind /usr/bin — a pane could resolve a different
        // binary than the user's terminal does.
        let (program, args) = with_shell(Some("/opt/homebrew/bin/fish"), || {
            interactive_login_command("true")
        });
        assert_eq!(program, "/opt/homebrew/bin/fish");
        assert_eq!(args[0], "-lic");
    }

    #[test]
    fn bare_posix_shells_are_not_asked_for_an_interactive_session() {
        // Nothing to read, and older dash rejects -l: a shell that fails to
        // start is worse than one missing an rc file it never had.
        for sh in ["/bin/sh", "sh", "/bin/dash"] {
            let (program, args) = with_shell(Some(sh), || interactive_login_command("true"));
            assert_eq!(program, sh);
            assert_eq!(args[0], "-lc", "{sh} should stay non-interactive");
        }
    }

    #[test]
    fn an_unset_or_blank_shell_falls_back_to_sh() {
        for value in [None, Some(""), Some("   ")] {
            let (program, args) = with_shell(value, || interactive_login_command("true"));
            assert_eq!(program, "/bin/sh", "SHELL={value:?}");
            assert_eq!(args[0], "-lc");
        }
    }

    #[test]
    fn the_script_is_passed_through_verbatim() {
        // The caller has already quoted it; a second round of escaping here
        // would corrupt paths with spaces.
        let script = "HARNESS_X='/tmp/a b' '/usr/bin/pi' '--mode' 'tui'";
        let (_, args) = with_shell(Some("/bin/zsh"), || interactive_login_command(script));
        assert_eq!(args[1], script);
    }

    #[test]
    fn the_shell_family_follows_the_programs_name() {
        for sh in ["/bin/sh", "/bin/bash", "/bin/zsh", "dash", "/bin/ksh", "/usr/local/bin/mksh"] {
            assert_eq!(ShellFamily::of(sh), ShellFamily::Posix, "{sh}");
        }
        // Git Bash, as Windows sets SHELL.
        assert_eq!(
            ShellFamily::of(r"C:\Program Files\Git\bin\bash.exe"),
            ShellFamily::Posix
        );
        assert_eq!(ShellFamily::of("/opt/homebrew/bin/fish"), ShellFamily::Fish);
        for other in ["/usr/bin/nu", "/bin/tcsh", "/bin/csh", "xonsh", "/usr/bin/elvish", ""] {
            assert_eq!(ShellFamily::of(other), ShellFamily::Unknown, "{other}");
        }
        assert_eq!(LoginShell::new("/usr/bin/fish").family(), ShellFamily::Fish);
    }

    #[test]
    fn posix_quoting_closes_escapes_and_reopens_a_single_quote() {
        assert_eq!(posix_quote("plain"), "'plain'");
        assert_eq!(posix_quote("it's"), r"'it'\''s'");
        assert_eq!(posix_quote(r"a\b"), r"'a\b'");
        assert_eq!(posix_quote(""), "''");
    }

    /// fish's own rules, pinned without fish installed: inside single
    /// quotes only `\\` and `\'` are escapes, everything else is literal.
    #[test]
    fn fish_quoting_escapes_backslash_and_single_quote_only() {
        assert_eq!(fish_quote("plain"), "'plain'");
        assert_eq!(fish_quote("it's"), r"'it\'s'");
        assert_eq!(fish_quote(r"a\b"), r"'a\\b'");
        assert_eq!(fish_quote(r"a\'b"), r"'a\\\'b'");
        assert_eq!(fish_quote(r"ends\"), r"'ends\\'");
        assert_eq!(fish_quote("$x `y` \"z\" ; é\nnext"), "'$x `y` \"z\" ; é\nnext'");
        assert_eq!(fish_quote(""), "''");
        assert_eq!(ShellFamily::Fish.quote("it's"), Some(fish_quote("it's")));
        assert_eq!(ShellFamily::Posix.quote("it's"), Some(posix_quote("it's")));
        assert_eq!(ShellFamily::Unknown.quote("it's"), None);
    }

    #[test]
    fn known_families_put_env_first_and_quote_every_word() {
        let args = ["--mode".to_string(), "it's".to_string()];
        let env = [("HARNESS_X".to_string(), r"a\b".to_string())];
        let posix = launch_line(ShellFamily::Posix, "/usr/bin/pi", &args, &env);
        assert_eq!(posix.script, r"HARNESS_X='a\b' '/usr/bin/pi' '--mode' 'it'\''s'");
        assert!(posix.env.is_empty());
        let fish = launch_line(ShellFamily::Fish, "/usr/bin/pi", &args, &env);
        assert_eq!(fish.script, r"HARNESS_X='a\\b' '/usr/bin/pi' '--mode' 'it\'s'");
        assert!(fish.env.is_empty());
        let script = launch_script(ShellFamily::Posix, "/usr/bin/pi", &[], &[]).script;
        assert_eq!(script, r#"'/usr/bin/pi'; exec "$SHELL" -li"#);
    }

    #[test]
    fn an_env_key_that_is_not_a_variable_name_is_left_out() {
        let env = [
            ("GOOD_1".to_string(), "v".to_string()),
            ("bad key".to_string(), "v".to_string()),
            ("1BAD".to_string(), "v".to_string()),
            ("".to_string(), "v".to_string()),
        ];
        for family in [ShellFamily::Posix, ShellFamily::Fish, ShellFamily::Unknown] {
            let line = launch_line(family, "/bin/true", &[], &env);
            assert!(line.script.contains("GOOD_1="), "{family:?}: {}", line.script);
            assert!(!line.script.contains("bad key"), "{family:?}: {}", line.script);
            assert!(!line.script.contains("1BAD"), "{family:?}: {}", line.script);
            assert!(!line.script.contains(" ="), "{family:?}: {}", line.script);
        }
    }

    /// Texts with every character a shell gives a meaning to.
    fn awkward_texts() -> Vec<String> {
        [
            "plain",
            "it's",
            r"back\slash",
            r"a\'b",
            r"ends\",
            r"\\",
            "\"double\"",
            "$HOME ${HOME} $(echo x)",
            "`echo x`",
            "a; b && c | d",
            "line one\nline two\n",
            "tab\there",
            "é ü 日本語",
            "* ? [a] ~ {a,b} !x #c %1",
            "",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    #[test]
    fn an_unknown_shell_gets_no_untrusted_text_on_the_line() {
        let texts = awkward_texts();
        let env: Vec<(String, String)> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| (format!("HARNESS_V{i}"), t.clone()))
            .collect();
        let line = launch_script(ShellFamily::Unknown, "/opt/agents/bin/agent", &texts, &env);
        // Only variable references, the plain program path and fixed words.
        for text in texts.iter().filter(|t| t.len() > 1) {
            assert!(!line.script.contains(text.as_str()), "{text:?} in {}", line.script);
        }
        for ch in ['\'', '\\', '`', '\n', '(', ')', '{', ';', '&', '|', '*', '?', '~', '!', '#']
        {
            let rest = line.script.replace("'/opt/agents/bin/agent'", "");
            let rest = rest.replace("; exec \"$SHELL\" -li", "");
            assert!(!rest.contains(ch), "{ch:?} in {}", line.script);
        }
        assert!(line.script.starts_with("env HARNESS_V0=\"$HARNESS_ARG_0\" "), "{}", line.script);
        assert!(line.script.contains(" '/opt/agents/bin/agent' "), "{}", line.script);
        // Every value arrives through its variable, in order.
        let values: Vec<&str> = line.env.iter().map(|(_, v)| v.as_str()).collect();
        let expected: Vec<&str> = texts.iter().chain(texts.iter()).map(String::as_str).collect();
        assert_eq!(values, expected);
        for (i, (name, _)) in line.env.iter().enumerate() {
            assert_eq!(name, &format!("{LAUNCH_ARG_PREFIX}{i}"));
            assert!(line.script.contains(&format!("\"${name}\"")), "{name}");
        }
        // A program path that needs quoting travels in a variable too.
        let line = launch_line(ShellFamily::Unknown, "/Users/x y/bin/agent", &[], &[]);
        assert_eq!(line.script, "\"$HARNESS_ARG_0\"");
        assert_eq!(line.env, [("HARNESS_ARG_0".to_string(), "/Users/x y/bin/agent".to_string())]);
    }

    // ---- Round trips through real shells ---------------------------------

    /// `name` on PATH (or the path itself, when absolute and present).
    #[cfg(unix)]
    fn find_shell(name: &str) -> Option<std::path::PathBuf> {
        let path = std::path::Path::new(name);
        if path.is_absolute() {
            return path.is_file().then(|| path.to_path_buf());
        }
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    }

    /// What a launch hands its program, read back through the shell at
    /// `shell` exactly as the app builds the line (including the closing
    /// `exec "$SHELL" -li`, here a stand-in that marks it ran).
    #[cfg(unix)]
    struct RoundTrip {
        dir: tempfile::TempDir,
        program: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl RoundTrip {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            // A program path that itself needs quoting.
            let bin = dir.path().join("agent's bin");
            std::fs::create_dir_all(&bin).unwrap();
            let program = bin.join("print args");
            // Each argument, then each HARNESS_V* value, NUL-terminated.
            std::fs::write(
                &program,
                "#!/bin/sh\nfor a in \"$@\"; do printf 'arg:%s\\0' \"$a\"; done\n\
                 i=0; while [ \"$i\" -lt \"$OO_TEST_ENV_COUNT\" ]; do \
                 eval \"v=\\${HARNESS_V$i}\"; printf 'env:%s\\0' \"$v\"; i=$((i+1)); done\n",
            )
            .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            let tail = dir.path().join("after");
            std::fs::write(&tail, "#!/bin/sh\nprintf 'tail:ran\\0'\n").unwrap();
            std::fs::set_permissions(&tail, std::fs::Permissions::from_mode(0o755)).unwrap();
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            RoundTrip { dir, program }
        }

        /// The words the program received, then its env values, then the tail.
        fn run(&self, shell: &std::path::Path, family: ShellFamily, texts: &[String]) -> Vec<String> {
            let env: Vec<(String, String)> = texts
                .iter()
                .enumerate()
                .map(|(i, t)| (format!("HARNESS_V{i}"), t.clone()))
                .collect();
            let line = launch_script(family, &self.program.to_string_lossy(), texts, &env);
            let home = self.dir.path().join("home");
            let mut command = std::process::Command::new(shell);
            command
                .args(["-c", &line.script])
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env("ZDOTDIR", &home)
                .env("SHELL", self.dir.path().join("after"))
                .env("OO_TEST_ENV_COUNT", texts.len().to_string())
                .env_remove("BASH_ENV")
                .env_remove("ENV")
                .stdin(std::process::Stdio::null());
            command.envs(line.env.iter().map(|(k, v)| (k, v)));
            let out = command.output().unwrap();
            assert!(
                out.status.success(),
                "{}: {}\n{}",
                shell.display(),
                String::from_utf8_lossy(&out.stderr),
                line.script
            );
            let mut words: Vec<String> = out
                .stdout
                .split(|b| *b == 0)
                .map(|w| String::from_utf8(w.to_vec()).unwrap())
                .collect();
            assert_eq!(words.pop().as_deref(), Some(""), "NUL-terminated");
            words
        }

        fn expected(texts: &[String]) -> Vec<String> {
            texts
                .iter()
                .map(|t| format!("arg:{t}"))
                .chain(texts.iter().map(|t| format!("env:{t}")))
                .chain(["tail:ran".to_string()])
                .collect()
        }
    }

    /// Every text comes back as one literal argument and one literal env
    /// value under each POSIX shell present, and the shell after the agent
    /// still starts.
    #[cfg(unix)]
    #[test]
    fn quoted_text_stays_one_argument_under_posix_shells() {
        let trip = RoundTrip::new();
        let texts = awkward_texts();
        let mut ran = Vec::new();
        for name in ["/bin/sh", "bash", "zsh", "dash", "ksh"] {
            let Some(shell) = find_shell(name) else {
                eprintln!("{name} not installed; skipped");
                continue;
            };
            assert_eq!(ShellFamily::of(&shell.to_string_lossy()), ShellFamily::Posix);
            let got = trip.run(&shell, ShellFamily::Posix, &texts);
            assert_eq!(got, RoundTrip::expected(&texts), "{}", shell.display());
            ran.push(name);
        }
        assert!(ran.contains(&"/bin/sh"));
    }

    /// The same under fish, when it is installed. CI sets
    /// `OO_REQUIRE_FISH` where it installs fish, so there this runs rather
    /// than skips.
    #[cfg(unix)]
    #[test]
    fn quoted_text_stays_one_argument_under_fish() {
        let Some(fish) = find_shell("fish") else {
            assert!(
                std::env::var_os("OO_REQUIRE_FISH").is_none(),
                "OO_REQUIRE_FISH is set but fish is not on PATH"
            );
            eprintln!("fish not on PATH; skipped");
            return;
        };
        let trip = RoundTrip::new();
        let texts = awkward_texts();
        let got = trip.run(&fish, ShellFamily::Fish, &texts);
        assert_eq!(got, RoundTrip::expected(&texts));
    }

    /// The collaboration credential reaches the agent's environment and its
    /// file is gone once the launch line ran, under each known shell
    /// present; under a shell the app doesn't know the file stays, named by
    /// `HARNESS_OO_TOKEN_FILE`, for `oo` to read.
    #[cfg(unix)]
    #[test]
    fn the_credential_file_is_read_into_the_agent_and_removed_by_its_launch() {
        let dir = tempfile::tempdir().unwrap();
        let shells = [
            ("/bin/sh", ShellFamily::Posix),
            ("bash", ShellFamily::Posix),
            ("zsh", ShellFamily::Posix),
            ("fish", ShellFamily::Fish),
            ("/bin/sh", ShellFamily::Unknown),
        ];
        for (name, family) in shells {
            let Some(shell) = find_shell(name) else {
                eprintln!("{name} not on PATH; skipped");
                continue;
            };
            // A name that reads like an option is still taken as a file.
            for named in [dir.path().join("agent's identity"), std::path::PathBuf::from("-identity")] {
                let path = dir.path().join(&named);
                std::fs::write(&path, "example-secret").unwrap();
                let env = [("HARNESS_OO_TOKEN_FILE".to_string(), named.display().to_string())];
                let line = launch_line(family, "/usr/bin/env", &[], &env);
                let out = std::process::Command::new(&shell)
                    .args(["-c", &line.script])
                    .current_dir(dir.path())
                    .env("HOME", dir.path())
                    .env("XDG_CONFIG_HOME", dir.path())
                    .env_remove("HARNESS_OO_TOKEN")
                    .env_remove("HARNESS_OO_TOKEN_FILE")
                    .envs(line.env.iter().map(|(k, v)| (k, v)))
                    .output()
                    .unwrap();
                let seen = String::from_utf8_lossy(&out.stdout);
                let var = |name: &str| seen.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).map(str::to_string);
                let what = format!("{name} {family:?}: {}", line.script);
                if family == ShellFamily::Unknown {
                    assert!(path.exists(), "{what}");
                    assert_eq!(var("HARNESS_OO_TOKEN_FILE"), Some(named.display().to_string()), "{what}");
                    std::fs::remove_file(&path).unwrap();
                } else {
                    assert_eq!(var("HARNESS_OO_TOKEN").as_deref(), Some("example-secret"), "{what}");
                    assert!(!path.exists(), "the file outlived the launch: {what}");
                    assert_eq!(var("HARNESS_OO_TOKEN_FILE"), None, "{what}");
                }
            }
        }
    }

    /// An unknown shell's line reads every value from its variable; any
    /// shell that expands `"$NAME"` (all of these) hands them over intact.
    #[cfg(unix)]
    #[test]
    fn values_reach_the_program_through_variables_under_an_unknown_shell() {
        let trip = RoundTrip::new();
        let texts = awkward_texts();
        for name in ["/bin/sh", "bash", "zsh", "fish"] {
            let Some(shell) = find_shell(name) else {
                continue;
            };
            let got = trip.run(&shell, ShellFamily::Unknown, &texts);
            assert_eq!(got, RoundTrip::expected(&texts), "{}", shell.display());
        }
    }
}
