//! The PATH a Finder-launched bundle *should* have had.
//!
//! A `.app` started from Finder, Spotlight or `open` inherits launchd's
//! environment, not the user's shell: `PATH=/usr/bin:/bin:/usr/sbin:/sbin`.
//! Every tool this app depends on lives somewhere else — `/opt/homebrew/bin`
//! (tmux, gh), `~/.cargo/bin` (rust-analyzer), `~/.local/bin` (claude) — so the
//! installed build reported a machine with nothing installed while `cargo run`
//! from a terminal, which inherits the shell's PATH, found everything. `git` was
//! the single exception, and only because macOS ships `/usr/bin/git`.
//!
//! That misreading is not confined to the requirements screen: `resolve_on_path`
//! picks the agent CLI, `tmux` is spawned by bare name, and the worktree badges
//! shell out to `gh`. All of them read this one variable, so it is repaired once,
//! before anything else runs.
//!
//! The repair is to ask the user's own login shell what PATH it exports —
//! the same answer they would get in a terminal, including whatever their
//! `.zprofile`/`.zshrc` builds up — and merge it over what launchd gave us.
//!
//! The same probe reports the shell's `XDG_CONFIG_HOME`, for agents (Muse)
//! whose config lives there: they start in that shell, so it is where they
//! look. It goes to `agent_runtime`, not into this process's environment,
//! whose `XDG_CONFIG_HOME` the UI reads for its own config.

use std::ffi::{OsStr, OsString};

use agent_runtime::LoginShellConfigHome;
use std::time::{Duration, Instant};

/// Markers around the PATH in the probe's output, so a shell profile that
/// prints a banner (or a version-manager's chatter) cannot be mistaken for the
/// answer.
const BEGIN: &str = "__OPENORCHESTRA_PATH_BEGIN__";
const END: &str = "__OPENORCHESTRA_PATH_END__";
const XDG_BEGIN: &str = "__OPENORCHESTRA_XDG_CONFIG_HOME_BEGIN__";
const XDG_END: &str = "__OPENORCHESTRA_XDG_CONFIG_HOME_END__";

/// The agents' own folder settings the probe also reports, for the app to
/// find their transcripts where the agents, which start in that shell, keep
/// them ([`login_shell_var`]).
pub const AGENT_DIR_VARS: [&str; 3] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR"];

/// The markers around `name`'s value in the probe's output.
fn var_markers(name: &str) -> (String, String) {
    (
        format!("__OPENORCHESTRA_ENV_{name}_BEGIN__"),
        format!("__OPENORCHESTRA_ENV_{name}_END__"),
    )
}

/// What the login shell last reported of [`AGENT_DIR_VARS`], set ones only.
static LOGIN_AGENT_DIRS: std::sync::RwLock<Vec<(String, OsString)>> = std::sync::RwLock::new(Vec::new());

/// `name`'s value in the user's login shell, when the probe asked it (one of
/// [`AGENT_DIR_VARS`]) and the shell set it to an absolute path. `None` when
/// the app was started from a shell: its own environment is that shell's.
pub fn login_shell_var(name: &str) -> Option<OsString> {
    LOGIN_AGENT_DIRS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.clone())
}

fn set_login_agent_dirs(dirs: Vec<(String, OsString)>) {
    *LOGIN_AGENT_DIRS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = dirs;
}

/// The [`AGENT_DIR_VARS`] the shell's answer `raw` sets, each to an
/// absolute path.
fn extract_agent_dirs(raw: &str) -> Vec<(String, OsString)> {
    AGENT_DIR_VARS
        .iter()
        .filter_map(|name| {
            let (begin, end) = var_markers(name);
            let dir = fenced(raw, &begin, &end).filter(|d| std::path::Path::new(d).is_absolute())?;
            Some((name.to_string(), OsString::from(dir)))
        })
        .collect()
}

/// How long the login shell gets before we give up and keep launchd's PATH. A
/// profile that blocks forever must not take the app down with it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The shell snippet that reports PATH and `XDG_CONFIG_HOME` between their
/// markers.
///
/// `XDG_CONFIG_HOME` comes from `printenv`, not an expansion: a profile that
/// turns on nounset (`set -u`, `setopt nounset`) aborts a command that
/// expands an unset variable, and `${VAR-}` is a syntax error in fish. It
/// has its own commands, after the PATH's, so nothing it does can cost the
/// PATH; `printenv` prints nothing for an unset variable.
fn probe_script() -> String {
    let mut script = format!(
        "printf '\\n%s%s%s\\n' '{BEGIN}' \"$PATH\" '{END}'; \
         printf '%s' '{XDG_BEGIN}'; printenv XDG_CONFIG_HOME; printf '%s\\n' '{XDG_END}'"
    );
    for name in AGENT_DIR_VARS {
        let (begin, end) = var_markers(name);
        script.push_str(&format!("; printf '%s' '{begin}'; printenv {name}; printf '%s\\n' '{end}'"));
    }
    script
}

/// The same, for Git Bash on Windows: its PATH is POSIX-spelled
/// (`/c/Users/me/.grok/bin:/usr/bin`); `cygpath -w -p` turns it into the
/// `C:\…;C:\…` list Windows APIs read, and `XDG_CONFIG_HOME`, when set,
/// gets the same treatment (`${VAR-}`, which is bash, so a `set -u` in
/// `.bashrc` can't abort it).
fn windows_probe_script() -> String {
    let mut script = format!(
        "printf '\\n%s%s%s\\n%s%s%s\\n' '{BEGIN}' \"$(cygpath -w -p \"$PATH\")\" '{END}' \
         '{XDG_BEGIN}' \"$([ -n \"${{XDG_CONFIG_HOME-}}\" ] && cygpath -w \"${{XDG_CONFIG_HOME-}}\")\" '{XDG_END}'"
    );
    for name in AGENT_DIR_VARS {
        let (begin, end) = var_markers(name);
        script.push_str(&format!(
            "; printf '%s%s%s\\n' '{begin}' \"$([ -n \"${{{name}-}}\" ] && cygpath -w \"${{{name}-}}\")\" '{end}'"
        ));
    }
    script
}

/// Pull the PATH back out of whatever the shell printed.
fn extract(raw: &str) -> Option<String> {
    between(raw, BEGIN, END)
}

/// What the shell's answer (`None`: it gave none) says of its
/// `XDG_CONFIG_HOME`. No markers is no answer, not "unset": Muse's hooks
/// stay off rather than replace hooks in a config dir we can't see. Nor is
/// a relative value a place: where the agent's shell resolves it from is
/// anyone's guess.
fn extract_config_home(raw: Option<&str>) -> LoginShellConfigHome {
    match raw.and_then(|raw| fenced(raw, XDG_BEGIN, XDG_END)) {
        None => LoginShellConfigHome::Unknown,
        Some("") => LoginShellConfigHome::Unset,
        Some(dir) if !std::path::Path::new(dir).is_absolute() => LoginShellConfigHome::Unknown,
        Some(dir) => LoginShellConfigHome::Set(dir.into()),
    }
}

/// The non-empty text between `begin` and `end` in `raw`.
fn between(raw: &str, begin: &str, end: &str) -> Option<String> {
    fenced(raw, begin, end)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The text between `begin` and `end` in `raw`, trimmed; `None` without
/// both markers.
fn fenced<'a>(raw: &'a str, begin: &str, end: &str) -> Option<&'a str> {
    let start = raw.find(begin)? + begin.len();
    let rest = &raw[start..];
    let stop = rest.find(end)?;
    Some(rest[..stop].trim())
}

/// Merge the login shell's PATH over the inherited one.
///
/// Shell entries come first: that is the order the user's own terminal resolves
/// in, so a Homebrew `git` shadowing `/usr/bin/git` in a terminal shadows it
/// here too. Inherited entries the shell did not mention are kept rather than
/// dropped — losing a directory would be a new failure of its own.
///
/// Relative entries (`.`, `bin`) are dropped: they would make which program
/// a spawn finds depend on a working folder.
fn merge(inherited: Option<&OsStr>, from_shell: &str) -> Option<OsString> {
    fn push(dirs: &mut Vec<std::path::PathBuf>, dir: std::path::PathBuf) {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }

    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    for dir in std::env::split_paths(from_shell) {
        push(&mut dirs, dir);
    }
    if dirs.is_empty() {
        return None;
    }
    for dir in inherited.into_iter().flat_map(std::env::split_paths) {
        push(&mut dirs, dir);
    }
    std::env::join_paths(dirs).ok()
}

/// Run `script` in the user's login shell and return what it printed.
///
/// `-l -i` because PATH is as often built in `.zshrc` (interactive) as in
/// `.zprofile` (login), and a probe that reads only one of them reports a PATH
/// the user does not recognise. stdout goes to a file rather than a pipe: a
/// chatty profile can outrun a 64 KiB pipe buffer we are not draining, and the
/// deadlock would be at startup, before any window exists to explain it.
fn ask_login_shell(script: &str) -> Option<String> {
    // Windows: no SHELL when Git wasn't installed at startup; Git Bash if it
    // is now (its rc files are what this probe reads).
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| crate::platform::git_bash().map(|p| p.to_string_lossy().into_owned()))?;
    // Its own file per probe (a Re-check can overlap another), removed when
    // this returns, however it returns.
    let out = tempfile::Builder::new()
        .prefix("openorchestra-path-")
        .tempfile()
        .ok()?;

    let mut child = os_compat::process::command(&shell)
        .args(["-l", "-i", "-c", script])
        .stdin(std::process::Stdio::null())
        .stdout(out.reopen().ok()?)
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Err(_) => break false,
            Ok(None) if Instant::now() >= deadline => {
                log::warn!("{shell} did not report its PATH within {PROBE_TIMEOUT:?}");
                let _ = child.kill();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let raw = std::fs::read_to_string(out.path()).ok();
    finished.then_some(raw).flatten()
}

/// Whether this process needs the repair at all.
///
/// A terminal on stdout means we were started from a shell and already have its
/// environment; the probe would cost a shell spawn to learn nothing. Finder,
/// Spotlight and `open` all give a bundle no tty, which is exactly the case that
/// needs fixing.
fn launched_without_a_shell() -> bool {
    use std::io::IsTerminal as _;
    !std::io::stdout().is_terminal() && !std::io::stdin().is_terminal()
}

/// What is known of the login shell's `XDG_CONFIG_HOME` when it won't be
/// asked; `None` when it will. Started from a shell, this process already has
/// that shell's environment. Started from Finder with the probe turned off
/// (`HARNESS_NO_LOGIN_PATH`), nothing is known, and treating this process's
/// own environment as the shell's would let Muse's hooks replace the user's.
fn config_home_without_probe(
    probe_off: bool,
    launched_without_a_shell: bool,
) -> Option<LoginShellConfigHome> {
    match (probe_off, launched_without_a_shell) {
        (_, false) => Some(LoginShellConfigHome::NotAsked),
        (true, true) => Some(LoginShellConfigHome::Unknown),
        (false, true) => None,
    }
}

/// Repair `PATH` in place when this process was launched without a shell.
///
/// Call once, first thing in `main`, before any thread exists: setting an
/// environment variable races with any other thread reading one.
pub fn hydrate_path() {
    let skip = std::env::var_os("HARNESS_NO_LOGIN_PATH").is_some();
    if let Some(known) = config_home_without_probe(skip, launched_without_a_shell()) {
        agent_runtime::set_login_shell_config_home(known);
        return;
    }
    let raw = ask_login_shell(&probe_script());
    agent_runtime::set_login_shell_config_home(extract_config_home(raw.as_deref()));
    set_login_agent_dirs(raw.as_deref().map(extract_agent_dirs).unwrap_or_default());
    let Some(from_shell) = raw.as_deref().and_then(extract) else {
        return;
    };
    let Some(merged) = merge(std::env::var_os("PATH").as_deref(), &from_shell) else {
        return;
    };
    log::info!("PATH from login shell: {}", merged.to_string_lossy());
    // SAFETY: `main` calls this before spawning any thread, so no other thread
    // can be reading the environment concurrently.
    unsafe { std::env::set_var("PATH", merged) };
}

/// Windows: add the directories Git Bash's login shell puts on PATH that
/// this process lacks, and say whether any were added.
///
/// CLI installers run from Git Bash (Grok's, for one) put themselves on
/// PATH in `~/.bashrc` only, so the app — which resolves agents itself —
/// reported them missing while a terminal ran them fine. Unlike
/// [`hydrate_path`] this only appends: Windows' own PATH keeps precedence,
/// and Git's directories (`usr\bin` holds a `find`, `sort` and `link`) are
/// left to bash, which adds them itself.
///
/// Safe to call while threads run on Windows, where the environment block
/// is locked (`std::env` and the OS both).
pub fn add_login_shell_dirs() -> bool {
    let raw = ask_login_shell(&windows_probe_script());
    agent_runtime::set_login_shell_config_home(extract_config_home(raw.as_deref()));
    if let Some(raw) = raw.as_deref() {
        set_login_agent_dirs(extract_agent_dirs(raw));
    }
    let Some(from_shell) = raw.as_deref().and_then(extract) else {
        return false;
    };
    let git_root = std::env::var_os("SHELL")
        .map(std::path::PathBuf::from)
        .and_then(|bash| Some(bash.parent()?.parent()?.to_path_buf()));
    let Some(added) = append_missing(
        std::env::var_os("PATH").as_deref(),
        &from_shell,
        git_root.as_deref(),
    ) else {
        return false;
    };
    log::info!("PATH: added from the login shell: {}", added.1.join(";"));
    // SAFETY: see above; this runs only on Windows.
    unsafe { std::env::set_var("PATH", added.0) };
    true
}

/// `inherited` plus the `from_shell` directories it lacks (compared without
/// case, trailing separator or `/` vs `\`, as Windows does), skipping any under
/// `skip_root`. `None` when nothing is new; else the new PATH and what was
/// added.
fn append_missing(
    inherited: Option<&OsStr>,
    from_shell: &str,
    skip_root: Option<&std::path::Path>,
) -> Option<(OsString, Vec<String>)> {
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let skip = skip_root.map(norm);
    let mut dirs: Vec<std::path::PathBuf> =
        inherited.into_iter().flat_map(std::env::split_paths).collect();
    let mut added = Vec::new();
    for dir in from_shell.split(';').map(str::trim).filter(|d| !d.is_empty()) {
        let dir = std::path::PathBuf::from(dir);
        let key = norm(&dir);
        let under_skip = skip
            .as_ref()
            .is_some_and(|root| key == *root || key.starts_with(&format!("{root}\\")));
        if !dir.is_absolute() || under_skip || dirs.iter().any(|d| norm(d) == key) {
            continue;
        }
        added.push(dir.to_string_lossy().into_owned());
        dirs.push(dir);
    }
    if added.is_empty() {
        return None;
    }
    Some((std::env::join_paths(dirs).ok()?, added))
}

#[cfg(test)]
mod tests {

    /// Two probes at once (a Re-check while another runs) each read their
    /// own shell's answer: they used to share one file named by the pid.
    #[cfg(unix)]
    #[test]
    fn overlapping_probes_each_get_their_own_answer() {
        if std::env::var_os("SHELL").is_none() {
            return;
        }
        let probes: Vec<_> = (0..2)
            .map(|_| std::thread::spawn(|| ask_login_shell(&probe_script())))
            .collect();
        for probe in probes {
            let raw = probe.join().unwrap().expect("the login shell answered");
            let path = extract(&raw).expect("the login shell reported its PATH");
            assert!(!path.is_empty());
        }
    }

    use super::*;

    #[test]
    fn path_is_extracted_from_a_chatty_profile() {
        // The regression this whole module exists for is a *silently wrong*
        // answer, so a profile that prints a banner must not be able to produce
        // one: the markers are what make the answer identifiable.
        let raw =
            format!("nvm: using v20\nWelcome back!\n\n{BEGIN}/opt/homebrew/bin:/usr/bin{END}\n");
        assert_eq!(extract(&raw).as_deref(), Some("/opt/homebrew/bin:/usr/bin"));
    }

    #[test]
    fn output_without_markers_is_not_a_path() {
        assert_eq!(extract(""), None);
        assert_eq!(extract("/opt/homebrew/bin:/usr/bin"), None);
        assert_eq!(
            extract(&format!("{BEGIN}/opt/homebrew/bin")),
            None,
            "unterminated"
        );
        assert_eq!(extract(&format!("{BEGIN}   {END}")), None, "empty PATH");
    }

    #[test]
    fn the_shells_config_home_comes_back_when_it_sets_one() {
        // Absolute on every platform (`/x` isn't on Windows).
        let cfg = std::env::temp_dir().join(".cfg");
        let raw = format!(
            "banner\n{BEGIN}/usr/bin{END}\n{XDG_BEGIN}{}{XDG_END}\n",
            cfg.display()
        );
        assert_eq!(extract(&raw).as_deref(), Some("/usr/bin"));
        assert_eq!(extract_config_home(Some(&raw)), LoginShellConfigHome::Set(cfg));
        // Relative: no place we can name.
        let raw = format!("{BEGIN}/usr/bin{END}\n{XDG_BEGIN}rel/cfg{XDG_END}\n");
        assert_eq!(extract_config_home(Some(&raw)), LoginShellConfigHome::Unknown);
        // Unset in the shell: an empty value between the markers.
        let raw = format!("{BEGIN}/usr/bin{END}\n{XDG_BEGIN}{XDG_END}\n");
        assert_eq!(extract_config_home(Some(&raw)), LoginShellConfigHome::Unset);
        // No markers, or no answer at all: unknown, not unset.
        let raw = format!("{BEGIN}/usr/bin{END}\n");
        assert_eq!(extract_config_home(Some(&raw)), LoginShellConfigHome::Unknown);
        assert_eq!(extract_config_home(None), LoginShellConfigHome::Unknown);
        let script = probe_script();
        assert!(script.contains("printenv XDG_CONFIG_HOME"), "{script}");
        assert!(!script.contains("$XDG_CONFIG_HOME"), "nounset-safe: {script}");
        let script = windows_probe_script();
        assert!(script.contains("\"${XDG_CONFIG_HOME-}\""), "{script}");
        assert!(!script.contains("$XDG_CONFIG_HOME"), "nounset-safe: {script}");
        for script in [probe_script(), windows_probe_script()] {
            assert!(script.contains(&format!("'{XDG_BEGIN}'")), "{script}");
        }
    }

    #[test]
    fn the_shells_agent_folders_come_back_when_it_sets_them() {
        let codex = std::env::temp_dir().join("codex home");
        let (cb, ce) = var_markers("CODEX_HOME");
        let (pb, pe) = var_markers("PI_CODING_AGENT_DIR");
        let (lb, le) = var_markers("CLAUDE_CONFIG_DIR");
        let raw = format!(
            "banner\n{BEGIN}/usr/bin{END}\n{cb}{}{ce}\n{pb}rel/pi{pe}\n{lb}{le}\n",
            codex.display()
        );
        // Set and absolute: kept. Relative or unset: not a place.
        assert_eq!(extract_agent_dirs(&raw), [("CODEX_HOME".to_string(), codex.into_os_string())]);
        assert!(extract_agent_dirs(&format!("{BEGIN}/usr/bin{END}\n")).is_empty());
        for script in [probe_script(), windows_probe_script()] {
            for name in AGENT_DIR_VARS {
                let (begin, end) = var_markers(name);
                assert!(script.contains(&format!("'{begin}'")) && script.contains(&format!("'{end}'")), "{script}");
                assert!(!script.contains(&format!("${name}")), "nounset-safe: {script}");
            }
        }
    }

    /// The probe as the app runs it reports the shell's agent folders,
    /// and nothing for one it leaves unset.
    #[cfg(unix)]
    #[test]
    fn the_probe_reports_the_shells_agent_folders() {
        let out = std::process::Command::new("/bin/sh")
            .args(["-u", "-c", &probe_script()])
            .env("CODEX_HOME", "/tmp/it's codex")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("PI_CODING_AGENT_DIR")
            .output()
            .unwrap();
        let raw = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            extract_agent_dirs(&raw),
            [("CODEX_HOME".to_string(), OsString::from("/tmp/it's codex"))]
        );
        assert!(extract(&raw).is_some());
    }

    #[test]
    fn a_finder_launch_with_the_probe_off_knows_nothing_of_the_shells_config() {
        assert_eq!(
            config_home_without_probe(true, true),
            Some(LoginShellConfigHome::Unknown)
        );
        // Started from a shell: this process's environment is the shell's.
        for probe_off in [true, false] {
            assert_eq!(
                config_home_without_probe(probe_off, false),
                Some(LoginShellConfigHome::NotAsked)
            );
        }
        assert_eq!(config_home_without_probe(false, true), None, "the shell is asked");
    }

    /// The probe as the app runs it reports the shell's own value.
    #[cfg(unix)]
    #[test]
    fn the_probe_reports_the_shells_config_home() {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &probe_script()])
            .env("XDG_CONFIG_HOME", "/tmp/it's cfg")
            .output()
            .unwrap();
        let raw = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            extract_config_home(Some(&raw)),
            LoginShellConfigHome::Set("/tmp/it's cfg".into())
        );
        assert!(extract(&raw).is_some());
    }

    /// A profile that turns on nounset (`set -u`, `setopt nounset`) must
    /// not cost the PATH when `XDG_CONFIG_HOME` is unset: the unset
    /// expansion used to abort the whole report.
    #[cfg(unix)]
    #[test]
    fn the_probe_survives_nounset_with_no_config_home() {
        let shells: [(&str, &[&str]); 2] = [
            ("/bin/bash", &["-u", "-c"]),
            ("/bin/zsh", &["-f", "-o", "nounset", "-c"]),
        ];
        for (shell, flags) in shells {
            if !std::path::Path::new(shell).exists() {
                continue;
            }
            let out = std::process::Command::new(shell)
                .args(flags)
                .arg(probe_script())
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("ZDOTDIR")
                .output()
                .unwrap();
            let raw = String::from_utf8_lossy(&out.stdout);
            assert!(extract(&raw).is_some(), "{shell}: no PATH in {raw:?}");
            assert_eq!(
                extract_config_home(Some(&raw)),
                LoginShellConfigHome::Unset,
                "{shell}: {raw:?}"
            );
        }
    }

    #[test]
    fn the_script_prints_the_live_path_between_the_markers() {
        let script = probe_script();
        assert!(script.contains("\"$PATH\""), "must expand PATH: {script}");
        assert!(script.contains(BEGIN) && script.contains(END), "{script}");
        // Single-quoted markers: an expansion here would rewrite the fence we
        // then search for.
        assert!(script.contains(&format!("'{BEGIN}'")), "{script}");
    }

    #[cfg(unix)] // `:`-separated PATHs; Windows has its own test below
    #[test]
    fn shell_directories_come_first_and_inherited_ones_survive() {
        let merged = merge(
            Some(OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin")),
            "/opt/homebrew/bin:/Users/x/.cargo/bin:/usr/bin:/bin",
        )
        .unwrap();
        assert_eq!(
            merged.to_string_lossy(),
            // Homebrew ahead of /usr/bin, as in a terminal; /usr/sbin and /sbin
            // kept even though the shell never mentioned them; no duplicates.
            "/opt/homebrew/bin:/Users/x/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn an_empty_shell_answer_leaves_path_alone() {
        // Better launchd's PATH than no PATH: an empty merge result would make
        // every tool unfindable, including the ones we could already see.
        assert_eq!(merge(Some(OsStr::new("/usr/bin")), ""), None);
        assert_eq!(merge(None, ""), None);
    }

    #[cfg(unix)] // `:`-separated PATHs; Windows has its own test below
    #[test]
    fn a_missing_inherited_path_is_not_an_error() {
        let merged = merge(None, "/opt/homebrew/bin:/usr/bin").unwrap();
        assert_eq!(merged.to_string_lossy(), "/opt/homebrew/bin:/usr/bin");
    }

    // Windows path semantics (`;`, drive letters): only meaningful there.
    #[cfg(windows)]
    #[test]
    fn windows_appends_only_what_bash_adds_beyond_git_itself() {
        let (path, added) = append_missing(
            Some(OsStr::new(r"C:\Windows\system32;C:\Users\me\AppData\Roaming\npm")),
            r"C:\Users\me\.grok\bin;C:\Program Files\Git\usr\bin;c:\windows\System32\;C:\Program Files\Git\mingw64\bin;C:\Users\me\AppData\Roaming\npm",
            Some(std::path::Path::new(r"C:\Program Files\Git")),
        )
        .unwrap();
        assert_eq!(added, [r"C:\Users\me\.grok\bin"]);
        assert_eq!(
            path.to_string_lossy(),
            r"C:\Windows\system32;C:\Users\me\AppData\Roaming\npm;C:\Users\me\.grok\bin"
        );
        // Nothing new: leave PATH alone.
        assert!(append_missing(Some(OsStr::new(r"C:\a")), r"C:\A\", None).is_none());
        // Git's own folders in `/` spelling are still Git's; a sibling folder
        // whose name merely starts the same is not.
        let (_, added) = append_missing(
            None,
            r"C:/Git/usr/bin;C:\GitTools\bin",
            Some(std::path::Path::new(r"C:\Git")),
        )
        .unwrap();
        assert_eq!(added, [r"C:\GitTools\bin"]);
    }

    #[test]
    fn the_windows_script_reports_a_windows_spelled_path() {
        let script = windows_probe_script();
        assert!(script.contains("cygpath -w -p"), "{script}");
        assert!(script.contains(&format!("'{BEGIN}'")), "{script}");
    }

    #[cfg(unix)] // `:`-separated PATHs; Windows has its own test below
    #[test]
    fn empty_entries_are_dropped_because_they_mean_the_current_directory() {
        // A trailing colon in someone's profile puts "." on PATH; inheriting it
        // would make tool discovery depend on the working directory.
        let merged = merge(Some(OsStr::new("/bin:")), "/opt/homebrew/bin::/usr/bin").unwrap();
        assert_eq!(merged.to_string_lossy(), "/opt/homebrew/bin:/usr/bin:/bin");
    }

    #[cfg(unix)]
    const RELATIVE_PATH_CHILD: &str = "OO_TEST_RELATIVE_PATH_CHILD";
    #[cfg(unix)]
    const RELATIVE_PATH_MARKER: &str = "OO_TEST_RELATIVE_PATH_MARKER";
    #[cfg(unix)]
    const RELATIVE_TOOL: &str = "oo-relative-path-probe-tool";

    /// Runs `program` by bare name with working folder `cwd`, and says
    /// whether it actually ran: it leaves `marker` behind, whatever the
    /// spawn itself reports.
    #[cfg(unix)]
    fn runs_from(
        program: &str,
        cwd: &std::path::Path,
        path: Option<&str>,
        marker: &std::path::Path,
    ) -> bool {
        let _ = std::fs::remove_file(marker);
        let mut command = std::process::Command::new(program);
        command.current_dir(cwd);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let _ = command.output();
        marker.exists()
    }

    /// A folder holding `rel-bin/<program>`, an executable that leaves the
    /// marker file `ran` in that folder; and the marker's path.
    #[cfg(unix)]
    fn folder_with_relative_tool(program: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("rel-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = dir.path().join("ran");
        let tool = bin.join(program);
        std::fs::write(
            &tool,
            format!("#!/bin/sh\n: > '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, marker)
    }

    /// Child half of the test below: this process's own PATH holds the
    /// relative entry, and it spawns the tool with the working folder the
    /// test names.
    #[cfg(unix)]
    #[test]
    fn relative_path_child() {
        let (Some(cwd), Some(marker)) = (
            std::env::var_os(RELATIVE_PATH_CHILD),
            std::env::var_os(RELATIVE_PATH_MARKER),
        ) else {
            return;
        };
        let ran = runs_from(
            RELATIVE_TOOL,
            std::path::Path::new(&cwd),
            None,
            std::path::Path::new(&marker),
        );
        println!("relative-path-child-ran={ran}");
    }

    /// Re-runs this test binary as [`relative_path_child`] in `own_cwd`, its
    /// PATH holding a relative entry, spawning the tool in `child_cwd`.
    #[cfg(target_os = "macos")]
    fn inherited_path_runs(
        own_cwd: &std::path::Path,
        child_cwd: &std::path::Path,
        marker: &std::path::Path,
    ) -> bool {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "login_env::tests::relative_path_child", "--nocapture"])
            .current_dir(own_cwd)
            .env(RELATIVE_PATH_CHILD, child_cwd)
            .env(RELATIVE_PATH_MARKER, marker)
            .env("PATH", "rel-bin:/usr/bin:/bin")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("relative-path-child-ran="), "{stdout}");
        stdout.contains("relative-path-child-ran=true")
    }

    /// Why relative PATH entries are dropped: a relative entry makes which
    /// program a spawn runs depend on a working folder. Set on the command,
    /// it is searched from the child's working folder. Inherited from this
    /// process, it runs (macOS `posix_spawnp`) only when this process's own
    /// working folder holds it as well; that half is asserted on macOS only.
    #[cfg(unix)]
    #[test]
    fn a_relative_path_entry_is_searched_from_a_working_folder() {
        let (dir, marker) = folder_with_relative_tool(RELATIVE_TOOL);
        let elsewhere = tempfile::tempdir().unwrap();
        let path = Some("rel-bin:/usr/bin:/bin");
        assert!(runs_from(RELATIVE_TOOL, dir.path(), path, &marker));
        assert!(!runs_from(RELATIVE_TOOL, elsewhere.path(), path, &marker));
        #[cfg(target_os = "macos")]
        {
            assert!(inherited_path_runs(dir.path(), dir.path(), &marker));
            assert!(!inherited_path_runs(elsewhere.path(), dir.path(), &marker));
            assert!(!inherited_path_runs(dir.path(), elsewhere.path(), &marker));
        }
    }

    #[cfg(unix)] // `:`-separated PATHs
    #[test]
    fn relative_entries_are_dropped_from_the_merged_path() {
        let merged = merge(
            Some(OsStr::new("/usr/bin:./bin:/bin")),
            "rel/bin:/opt/homebrew/bin:.:bin:/usr/bin",
        )
        .unwrap();
        assert_eq!(merged.to_string_lossy(), "/opt/homebrew/bin:/usr/bin:/bin");
        // Only relative entries from the shell: nothing to merge.
        assert_eq!(merge(Some(OsStr::new("/usr/bin")), "bin:."), None);
    }
}
