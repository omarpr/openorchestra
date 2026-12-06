//! agent-runtime — the agent-agnostic layer (architecture §4.5–4.6, D12).
//!
//! **The substrate is the terminal.** Running an agent means spawning that
//! vendor's own CLI in the worktree's pty, exactly as the harness already does
//! for pi. Every agent works that way; nothing here is required for an agent to
//! be usable.
//!
//! What this crate adds on top is the *optional* enhancement: an
//! [`AgentRuntime`] per vendor that knows (a) which command to run plus any
//! per-agent config to drop in, and (b) — where the agent exposes a signal
//! surface — how that agent's native "needs input" event normalizes into the
//! same three states the sidebar already consumes.
//!
//! Signal fidelity is deliberately heterogeneous and reported honestly via
//! [`WaitFidelity`] (R11): an agent with no signal surface still runs fully in
//! its terminal, it just shows a coarser status and raises no notification.
//!
//! UI-free like `worktrees` / `forge` / `status-watch`, so the same layer can
//! drive batch evals with no window.

mod antigravity;
mod bus;
mod claude_code;
mod codex;
mod configurable;
mod grok;
mod kimi;
mod muse;
mod opencode;
mod pi;
pub mod sse;
mod status_file;
mod task_context;

pub use antigravity::AntigravityRuntime;
pub use bus::Bus;
pub use claude_code::ClaudeCodeRuntime;
pub use codex::CodexRuntime;
pub use configurable::{
    harness_status_shim_command, harness_status_shim_path, materialize_harness_status_shim,
    ConfigurableRuntime, HookInstall, SignalProfile,
};
pub use grok::GrokRuntime;
pub use kimi::KimiRuntime;
pub use muse::MuseRuntime;
pub use opencode::OpenCodeRuntime;
pub use pi::PiRuntime;
pub use status_file::StatusFileSource;
pub use task_context::{
    apply_task_context, context_rides_opener, set_task_context_env, shell_command_with_task_context,
    takes_system_prompt, task_context_prompt, toml_basic_string, HARNESS_TASK_CONTEXT,
};

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use status_watch::{read_status_file, status_path, AgentState, ToolCall};
pub use worktrees::AgentKind;

/// Why an agent is waiting, when it tells us (§4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// Blocked on an approval / permission prompt.
    PermissionPrompt,
    /// Blocked at an idle prompt, waiting for the next instruction.
    IdlePrompt,
    /// Not blocked — the turn simply finished.
    TurnComplete,
    None,
}

/// How much to trust an agent's "waiting" signal (R11). The UI reflects this
/// rather than pretending every agent reports the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitFidelity {
    /// A real, out-of-band "I am blocked on you" event.
    Exact,
    /// Only coarser evidence — e.g. turn-complete, but no approval signal.
    BestEffort,
    /// No signal surface at all; the terminal is the whole story.
    TerminalOnly,
}

/// How an adapter's enhancement arrives, if at all (§4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalKind {
    /// Writes the shared `.harness/status.json` (pi, and Claude Code via a hook
    /// shim). Consumed by [`StatusFileSource`], not by the adapter itself.
    StatusFile,
    /// Server-sent events from the agent's local HTTP server. No built-in
    /// adapter declares it now; OpenCode 1.x's SSE survives only as that
    /// adapter's fallback stream.
    Sse,
    /// A `notify` program the agent invokes (Codex).
    Notify,
    /// Agent Client Protocol over JSON-RPC (Kimi via `kimi acp`).
    Acp,
    /// Terminal-only — a supported first-class case, not a failure.
    None,
}

/// One normalized status update for a worktree, from any adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSignal {
    pub worktree_root: PathBuf,
    /// The terminal that produced the update, when the launch is tracked.
    pub tab_id: Option<u64>,
    pub kind: AgentKind,
    pub state: AgentState,
    pub reason: WaitReason,
    /// Path to the agent's session transcript, when the adapter exposes one —
    /// the harvesting hook for §6.4 / M7.
    pub session_file: Option<PathBuf>,
    /// The tool the agent is about to run, when the adapter reports one.
    pub tool: Option<ToolCall>,
}

impl AgentSignal {
    /// Whether this transition should raise a native "needs input"
    /// notification (§4.6). Only an exact signal may claim the user is
    /// actually blocked — a best-effort adapter reporting turn-complete must
    /// not be dressed up as "input needed".
    pub fn should_notify(&self, fidelity: WaitFidelity) -> bool {
        self.state == AgentState::Waiting && fidelity == WaitFidelity::Exact
    }

    /// Whether this signal warrants a "finished — your turn" notification.
    ///
    /// Distinct from [`should_notify`] and deliberately more permissive on
    /// fidelity: R11 forbids dressing a best-effort signal up as "input
    /// needed", but "the turn ended" is *exactly* what a best-effort adapter
    /// (Codex's notify, pi's status file) actually knows. Only the edge
    /// counts — Running → Idle — so an agent that idles at startup stays
    /// quiet.
    pub fn should_notify_finished(
        &self,
        previous: Option<AgentState>,
        fidelity: WaitFidelity,
    ) -> bool {
        previous == Some(AgentState::Running)
            && self.state == AgentState::Idle
            && fidelity != WaitFidelity::TerminalOnly
    }
}

/// The fidelity an adapter of this kind declares, without building one.
///
/// The signal path needs this when a status file changes for a worktree
/// whose agent tab was never opened this session: the per-worktree fidelity
/// cache only fills on spawn, and defaulting to `TerminalOnly` silently
/// swallowed every notification after an app restart.
pub fn fidelity_for(kind: &AgentKind) -> WaitFidelity {
    match kind {
        AgentKind::Pi => WaitFidelity::BestEffort,
        AgentKind::OpenCode => WaitFidelity::Exact,
        AgentKind::Codex => WaitFidelity::BestEffort,
        AgentKind::ClaudeCode | AgentKind::Grok => WaitFidelity::Exact,
        AgentKind::Muse | AgentKind::Antigravity => WaitFidelity::BestEffort,
        AgentKind::Kimi | AgentKind::Other(_) => WaitFidelity::TerminalOnly,
    }
}

/// The command to run in the worktree's pty.
///
/// Deliberately data, not a `std::process::Command`: the terminal pane builds
/// its own pty spawn from this, and tests can assert on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    /// Absolute path to the resolved binary.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Short label for the tab / status bar (e.g. `"pi"`).
    pub label: String,
}

/// One vendor's adapter (§4.5).
///
/// The harness bundles, redistributes, and links none of these agents — each is
/// the user's own installed CLI resolved from `$PATH` and run as a separate
/// subprocess, so there is no license coupling and no ToS concern (R12).
pub trait AgentRuntime: Send + Sync {
    fn kind(&self) -> AgentKind;

    /// How much to trust this adapter's `Waiting` (R11).
    fn fidelity(&self) -> WaitFidelity;

    /// How the optional enhancement arrives, if at all.
    fn signal_kind(&self) -> SignalKind;

    /// Paths this adapter writes into the worktree, for the caller to add to
    /// the repo's local git excludes.
    ///
    /// The harness runs inside the user's own repositories, so anything it
    /// drops there would otherwise show up as uncommitted changes in their
    /// project — and in Claude Code's case carry a machine-specific absolute
    /// path that must never be committed.
    fn ignored_paths(&self) -> &'static [&'static str] {
        &[]
    }

    /// Prepare the worktree before spawning: drop in whatever per-agent config
    /// enables the signal surface (a pi extension, a `.claude/settings.json`
    /// hook, a `notify` entry). Must be idempotent — it runs on every spawn.
    ///
    /// A failure here is never fatal: the agent still runs in its terminal, it
    /// just loses the enhancement. Callers should log and continue.
    fn on_spawn(&self, worktree_root: &Path) -> std::io::Result<()>;

    /// The CLI to run in the pty, or `None` when the binary is not installed —
    /// in which case the caller falls back to a plain shell rather than
    /// failing, since a terminal is still useful.
    fn command(&self, worktree_root: &Path) -> Option<AgentCommand>;

    /// Apply adapter-specific launch wiring after the app has resolved overrides and resume args.
    fn prepare_launch(&self, command: AgentCommand) -> AgentCommand {
        command
    }

    /// A stream of signals this adapter produces itself.
    ///
    /// `None` for adapters whose signal arrives through a shared source instead
    /// (anything with [`SignalKind::StatusFile`] — see [`StatusFileSource`]),
    /// and for terminal-only agents.
    fn subscribe(&self) -> Option<crossbeam_channel::Receiver<AgentSignal>> {
        None
    }
}

/// The binary name and default args a kind launches, for any caller that
/// touches an agent CLI outside an adapter — presence checks, sidecar
/// spawns, the settings display.
///
/// This does NOT define anything: each agent's `PROGRAM` / `DEFAULT_ARGS`
/// consts in its own module are the single definition, shared with that
/// adapter's `command()`.
pub fn default_invocation(kind: &AgentKind) -> (&str, &'static [&'static str]) {
    match kind {
        AgentKind::Pi => (pi::PROGRAM, pi::DEFAULT_ARGS),
        AgentKind::OpenCode => (opencode::PROGRAM, opencode::DEFAULT_ARGS),
        AgentKind::ClaudeCode => (claude_code::PROGRAM, claude_code::DEFAULT_ARGS),
        AgentKind::Codex => (codex::PROGRAM, codex::DEFAULT_ARGS),
        AgentKind::Kimi => (kimi::PROGRAM, kimi::DEFAULT_ARGS),
        AgentKind::Grok => (grok::PROGRAM, grok::DEFAULT_ARGS),
        AgentKind::Muse => (muse::PROGRAM, muse::DEFAULT_ARGS),
        AgentKind::Antigravity => (antigravity::PROGRAM, antigravity::DEFAULT_ARGS),
        other => (other.as_str(), &[]),
    }
}

/// The args that launch `kind` without prompts, for a factory stage of an
/// `unattended` workflow: they replace the kind's default permission args
/// (see [`default_invocation`]). `None` when the kind has no such mode.
///
/// Each agent's `UNATTENDED_ARGS` const in its own module is the single
/// definition, checked against that CLI's `--help`.
pub fn unattended_args(kind: &AgentKind) -> Option<Vec<String>> {
    let args = match kind {
        AgentKind::Pi => pi::UNATTENDED_ARGS,
        AgentKind::OpenCode => opencode::UNATTENDED_ARGS,
        AgentKind::ClaudeCode => claude_code::UNATTENDED_ARGS,
        AgentKind::Codex => codex::UNATTENDED_ARGS,
        AgentKind::Kimi => kimi::UNATTENDED_ARGS,
        AgentKind::Grok => grok::UNATTENDED_ARGS,
        AgentKind::Muse => muse::UNATTENDED_ARGS,
        AgentKind::Antigravity => antigravity::UNATTENDED_ARGS,
        AgentKind::Other(_) => None,
    }?;
    Some(args.iter().map(|s| s.to_string()).collect())
}

/// How a factory stage hands an agent its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opener {
    /// On the launch line, after every other flag.
    Args(Vec<String>),
    /// Typed into the agent once it is up: its CLI takes no opening prompt
    /// that keeps the session open.
    Typed,
}

/// How a factory stage gives `kind` its first turn, `prompt`: `None` for a
/// kind the factory cannot hand a turn to (and so cannot run).
///
/// - Claude Code, Codex and pi: `-- <prompt>`.
/// - Antigravity: `-i <prompt>`; `agy` refuses a positional prompt.
pub fn stage_opener(kind: &AgentKind, prompt: &str) -> Option<Opener> {
    let args = |flag: &str| Some(Opener::Args(vec![flag.to_string(), prompt.to_string()]));
    match kind {
        AgentKind::ClaudeCode | AgentKind::Codex | AgentKind::Pi => args("--"),
        AgentKind::Antigravity => args(antigravity::PROMPT_FLAG),
        _ => None,
    }
}

/// The args that let an unattended `kind` start in `folder` (its real path)
/// without asking to trust it, for this launch only. Antigravity's
/// `--settings`; empty for every other kind, whose trust is written to its
/// own config before launch, or never asked for.
pub fn unattended_trust_args(kind: &AgentKind, folder: &Path) -> Vec<String> {
    match kind {
        AgentKind::Antigravity => antigravity::trusted_folder_args(folder),
        _ => Vec::new(),
    }
}

/// The extra unattended args that let `kind` commit from a worktree whose
/// own git dir is `git_dir` (`--absolute-git-dir`) and whose repo's is
/// `common_dir` (`--git-common-dir`): only Codex needs them, since its
/// sandbox keeps `.git` read-only. Empty for every other kind.
pub fn unattended_git_args(kind: &AgentKind, git_dir: &Path, common_dir: &Path) -> Vec<String> {
    match kind {
        AgentKind::Codex => codex::writable_roots_args(git_dir, common_dir),
        _ => Vec::new(),
    }
}

/// `args` rewritten to continue the agent's most recent conversation **in the
/// directory it is launched in**, for a restart after the agent went missing
/// (computer restart, agent quit). `None` when the kind has no
/// directory-scoped continue: a resume that could land in another folder's
/// conversation is worse than a fresh start, so those kinds restart fresh.
///
/// - Claude Code `--continue`: "most recent conversation in the current directory".
/// - pi `--continue`: "most recent session for the current directory".
/// - Grok `--continue`: "most recent session for the current working directory".
/// - Codex `resume --last`: `resume` filters by cwd unless `--all` is given.
/// - Muse `resume --last`: "the most recent session in this workspace".
/// - Antigravity `--continue`: its conversations are scoped to the folder it
///   was launched in.
/// - OpenCode `--continue` is "the last session" of a *project*, which sibling
///   worktrees of one repo can share, so it is not used.
///
/// Muse and Antigravity take the task context as their opening prompt (they
/// have no system-prompt flag), which a continue would send again as a new
/// turn, so it is dropped: the conversation being continued already has it.
pub fn continue_args(kind: &AgentKind, args: &[String]) -> Option<Vec<String>> {
    let owned = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match kind {
        AgentKind::ClaudeCode | AgentKind::Pi | AgentKind::Grok => {
            let mut out = args.to_vec();
            out.push("--continue".into());
            Some(out)
        }
        AgentKind::Codex => {
            let mut out = owned(&["resume", "--last"]);
            out.extend(args.iter().cloned());
            Some(out)
        }
        AgentKind::Muse => {
            let mut out = owned(&["resume", "--last"]);
            out.extend(without_task_context(kind, args));
            Some(out)
        }
        AgentKind::Antigravity => {
            let mut out = without_task_context(kind, args);
            out.push("--continue".into());
            Some(out)
        }
        _ => None,
    }
}

/// `args` without the opening prompt [`apply_task_context`] gave `kind`:
/// Muse's positional prompt, Antigravity's `-i <prompt>`.
fn without_task_context(kind: &AgentKind, args: &[String]) -> Vec<String> {
    let is_context = |a: &String| a.starts_with(task_context::TASK_CONTEXT_HEADER);
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let flag_then_context = *kind == AgentKind::Antigravity
            && args[i] == antigravity::PROMPT_FLAG
            && args.get(i + 1).is_some_and(is_context);
        if flag_then_context {
            i += 2;
            continue;
        }
        if !(*kind == AgentKind::Muse && is_context(&args[i])) {
            out.push(args[i].clone());
        }
        i += 1;
    }
    out
}

/// Whether `dir` has a saved conversation for [`continue_args`] to pick up.
/// `Some(false)` lets a restart start fresh straight away instead of
/// launching a continue that fails ("No conversation found to continue")
/// and leaves the agent stopped. `None` when the kind's storage is not known
/// here: the caller tries continuing and falls back on the next click.
///
/// Claude Code keeps conversations as `*.jsonl` under
/// `$CLAUDE_CONFIG_DIR` (default `~/.claude`) `/projects/<dir>`, with every
/// non-alphanumeric character of the absolute path turned into `-`.
pub fn has_conversation(kind: &AgentKind, dir: &Path) -> Option<bool> {
    match kind {
        AgentKind::ClaudeCode => {
            let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))?;
            let projects = config.join("projects").join(claude_project_slug(dir));
            let found = std::fs::read_dir(&projects)
                .map(|entries| {
                    entries
                        .flatten()
                        .any(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                })
                .unwrap_or(false);
            Some(found)
        }
        _ => None,
    }
}

/// Claude Code's folder name for a working directory's conversations.
pub fn claude_project_slug(dir: &Path) -> String {
    dir.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn install_remote_tab_helper(state_dir: &Path) -> std::io::Result<()> {
    const HELPER: &str = include_str!("../shims/remote-tab.mjs");
    install_shim(&state_dir.join("shims/remote-tab.mjs"), HELPER)
}

/// Write `contents` to `target` atomically, unless it already holds them.
/// The temp file beside it gets a fresh random name, created exclusively, so
/// a link planted at a guessable name in someone's checkout is never
/// written through; the rename then replaces `target` itself.
fn install_shim(target: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    if std::fs::read_to_string(target).is_ok_and(|text| text == contents) {
        return Ok(());
    }
    let dir = target.parent().expect("shim path has a parent");
    os_compat::private_fs::create_private_dirs(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(contents.as_bytes())?;
    persist_shim(tmp, target, contents)
}

/// What the app learned of the `XDG_CONFIG_HOME` the user's login shell
/// exports. Agents run in that shell, so it can point them at config this
/// process's environment doesn't name: an app started from Finder inherits
/// no shell profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LoginShellConfigHome {
    /// The shell wasn't asked: the app was started from it, so its own
    /// environment already says.
    #[default]
    NotAsked,
    /// The shell sets this.
    Set(PathBuf),
    /// The shell sets none.
    Unset,
    /// The shell was asked and gave no usable answer: it may set one this
    /// process can't see, so config that matters is treated as unknown.
    Unknown,
}

static LOGIN_SHELL_CONFIG_HOME: std::sync::RwLock<LoginShellConfigHome> =
    std::sync::RwLock::new(LoginShellConfigHome::NotAsked);

/// Record what the user's login shell said of `XDG_CONFIG_HOME`. Kept here
/// rather than set on the process, whose own `XDG_CONFIG_HOME` the app's UI
/// reads.
pub fn set_login_shell_config_home(value: LoginShellConfigHome) {
    *LOGIN_SHELL_CONFIG_HOME
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
}

pub(crate) fn login_shell_config_home() -> LoginShellConfigHome {
    LOGIN_SHELL_CONFIG_HOME
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Whether writing hook files under `root` (a checkout: the repo's content,
/// not the user's) could land outside it: one of `dirs` (relative to `root`)
/// exists but is not a real folder, a link to one included, or one of
/// `files` is a link (it would be read, and its target copied into the
/// checkout). Missing ones are fine: we create them. `symlink_metadata`, so
/// a dangling link counts too.
pub(crate) fn checkout_path_is_unsafe(root: &Path, dirs: &[&str], files: &[&str]) -> bool {
    let meta = |rel: &str| std::fs::symlink_metadata(root.join(rel)).ok();
    dirs.iter().any(|rel| meta(rel).is_some_and(|m| !m.is_dir()))
        || files
            .iter()
            .any(|rel| meta(rel).is_some_and(|m| m.file_type().is_symlink()))
}

/// Remove a tab's status file (`None`: the worktree-wide one) from the
/// checkout at `worktree_root`, as closing the tab does. Nothing is removed
/// when `.harness` there is a link: the checkout is the repo's content, and
/// the delete would land in the folder it points at. A status file that is
/// itself a link is removed as a link, never followed. Best-effort: a file
/// already gone is fine.
pub fn remove_status_file(worktree_root: &Path, tab_id: Option<u64>) {
    if checkout_path_is_unsafe(worktree_root, &[".harness"], &[]) {
        return;
    }
    let _ = std::fs::remove_file(status_path(worktree_root, tab_id));
}

/// The JSON object in a checkout settings file we merge our hooks into:
/// empty when there is no file (or only whitespace), `None` when it can't be
/// read or isn't a JSON object. Such a file is the repo's or the user's, so
/// it is neither overwritten with ours nor allowed to fail the spawn.
pub(crate) fn read_checkout_settings(
    path: &Path,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Default::default()),
        Err(_) => return None,
    };
    if text.trim().is_empty() {
        return Some(Default::default());
    }
    match serde_json::from_str(&text) {
        Ok(serde_json::Value::Object(root)) => Some(root),
        _ => None,
    }
}

/// Where a hooks file [`update_agent_hooks`] writes sits, which decides how
/// a link there is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HooksFileAt {
    /// The user's own global config (`~/.codex`, `~/.cursor`): a linked
    /// file is written through to the file it points at, keeping its mode
    /// ([`replace_user_config`]).
    UserConfig,
    /// A checkout: a link there is replaced, never written through
    /// ([`install_shim`]).
    Checkout,
}

/// Update a user hooks file atomically, keeping concurrent launches from
/// replacing each other's registrations.
fn update_agent_hooks(
    dir: &Path,
    at: HooksFileAt,
    update: impl FnOnce(&mut serde_json::Value) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::fs;
    use std::io;

    // The folder is taken as it is (a linked config folder is the user's
    // choice); a link at the lock's own name is refused, not followed.
    let lock = os_compat::private_fs::PrivateDir::open(dir, Path::new(""))?
        .open_lock(".openorchestra-hooks.lock")?;
    lock.lock()?;
    let path = dir.join("hooks.json");
    let existing = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut root: serde_json::Value = if existing.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(&existing).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} does not parse: {error}", path.display()),
            )
        })?
    };
    if !root.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "hooks.json is not an object",
        ));
    }
    let previous = root.clone();
    update(&mut root)?;
    if root != previous {
        let text = serde_json::to_string_pretty(&root)? + "\n";
        match at {
            HooksFileAt::UserConfig => replace_user_config(&path, &text)?,
            HooksFileAt::Checkout => install_shim(&path, &text)?,
        }
    }
    Ok(())
}

/// Replace a config file the user owns (`~/.codex/config.toml`, a global
/// `hooks.json`) with `text` in one step, as the user keeps it: a linked
/// file is written through to the file it points at (the link stays), and
/// the file keeps its mode. The new text goes to a fresh, randomly named
/// temp file beside the target, renamed over it.
pub(crate) fn replace_user_config(file: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let target = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let dir = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} has no folder", target.display()),
        )
    })?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    if let Ok(meta) = std::fs::metadata(&target) {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.as_file().sync_all()?;
    persist_shim(tmp, &target, text)
}

/// The default launch command for a kind, as one displayable line — e.g.
/// `"claude --permission-mode auto"`.
///
/// The settings UI shows and prefills this string so what the user sees is
/// exactly what an un-overridden spawn runs.
pub fn default_command_display(kind: &AgentKind) -> String {
    let (program, args) = default_invocation(kind);
    std::iter::once(program)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Find an executable named `program` on `$PATH`.
///
/// Deliberately does not consult `$SHELL` or a bundled copy: §4.5/R12 rests on
/// this being *the user's own installed, authenticated CLI*. A `program`
/// that is not a bare name ([`is_program_name`]) finds nothing: joined to a
/// PATH folder, a path would name a file outside it.
pub fn resolve_on_path(program: &str) -> Option<PathBuf> {
    if !is_program_name(program) {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    let names = os_compat::Os::CURRENT.executable_names(program);
    std::env::split_paths(&path_var)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| is_executable(candidate))
}

/// Whether `program` is a bare program name, as every agent's is: not
/// empty, and no path separator, drive prefix or `..` in it.
pub(crate) fn is_program_name(program: &str) -> bool {
    !program.is_empty()
        && program != "."
        && !program.contains(['/', '\\', ':'])
        && !program.contains("..")
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Pick the adapter for a worktree's recorded [`AgentKind`].
///
/// Unknown kinds (a registry written by a newer build) fall back to a
/// terminal-only adapter that runs the kind's own name as the command — the
/// honest behavior: we can still launch it, we just have no signal.
///
/// Custom agents with a configured [`SignalProfile`] should use
/// [`runtime_for_with_signal`] so hooks and fidelity apply.
pub fn runtime_for(
    kind: &AgentKind,
    worktree_root: &Path,
    state_dir: &Path,
) -> Box<dyn AgentRuntime> {
    runtime_for_with_signal(kind, worktree_root, state_dir, None)
}

/// Like [`runtime_for`], but applies `signal` to [`AgentKind::Other`].
///
/// Built-in kinds ignore `signal` — they keep their dedicated adapters.
/// `Other` with `Some(profile)` gets a [`ConfigurableRuntime`]; without, the
/// terminal-only baseline.
pub fn runtime_for_with_signal(
    kind: &AgentKind,
    worktree_root: &Path,
    state_dir: &Path,
    signal: Option<SignalProfile>,
) -> Box<dyn AgentRuntime> {
    match kind {
        AgentKind::Pi => Box::new(PiRuntime::new(state_dir)),
        AgentKind::OpenCode => {
            Box::new(OpenCodeRuntime::new(worktree_root).with_state_dir(state_dir))
        }
        AgentKind::ClaudeCode => Box::new(ClaudeCodeRuntime::new(state_dir)),
        AgentKind::Codex => Box::new(CodexRuntime::new(state_dir)),
        AgentKind::Kimi => Box::new(KimiRuntime),
        AgentKind::Grok => Box::new(GrokRuntime::new(state_dir)),
        AgentKind::Muse => Box::new(MuseRuntime::new(state_dir)),
        AgentKind::Antigravity => Box::new(AntigravityRuntime::new(state_dir)),
        other => match signal {
            Some(profile) => Box::new(ConfigurableRuntime::new(other.clone(), state_dir, profile)),
            None => Box::new(TerminalOnlyRuntime::new(other.clone())),
        },
    }
}

/// The baseline adapter: run the agent's CLI, offer no signal.
///
/// This is what every agent gets before its dedicated adapter exists, and what
/// agents with no signal surface (Kimi's TUI) get permanently.
pub struct TerminalOnlyRuntime {
    kind: AgentKind,
}

impl TerminalOnlyRuntime {
    pub fn new(kind: AgentKind) -> Self {
        TerminalOnlyRuntime { kind }
    }
}

impl AgentRuntime for TerminalOnlyRuntime {
    fn kind(&self) -> AgentKind {
        self.kind.clone()
    }

    fn fidelity(&self) -> WaitFidelity {
        WaitFidelity::TerminalOnly
    }

    fn signal_kind(&self) -> SignalKind {
        SignalKind::None
    }

    fn on_spawn(&self, _worktree_root: &Path) -> std::io::Result<()> {
        Ok(())
    }

    fn command(&self, _worktree_root: &Path) -> Option<AgentCommand> {
        // Same single source as the dedicated adapters: known kinds get their
        // module's PROGRAM / DEFAULT_ARGS (claude-code's binary is `claude`),
        // unknown kinds run their own wire string with no args.
        let (program, args) = default_invocation(&self.kind);
        Some(AgentCommand {
            program: resolve_on_path(program)?,
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            label: program.to_string(),
        })
    }
}

/// Re-export of the OpenCode 1.x event classifier (the SSE fallback), so the
/// mapping table in §4.5 can be asserted directly without exposing the whole
/// module.
pub use opencode::classify as opencode_classify;

/// Whether `haystack` (a serialized hook entry or command) mentions `marker`
/// (a shim path). JSON, TOML and `{:?}` all escape a Windows path's `\` as
/// `\\`, so a plain `contains` never matched there and every spawn appended
/// another copy of our hooks. Unix paths have no backslashes: unchanged.
pub(crate) fn mentions(haystack: &str, marker: &str) -> bool {
    haystack.contains(marker)
        || (marker.contains('\\') && haystack.contains(&marker.replace('\\', "\\\\")))
}

/// Whether `slug` is usable as a custom agent's key: non-empty and only
/// `[A-Za-z0-9_-]`. Hook commands and launch env carry it, so prefs loaded
/// from disk are held to it too, not only the settings form.
pub fn is_valid_agent_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The hook command that runs a status shim with node.
///
/// The agents run hook commands through a shell, and the shim lives under
/// the state dir, so a space or `$` in the user's home must stay part of the
/// path. On Mac and Linux it is single-quoted. On Windows the agents use Git
/// Bash, where an unquoted `C:\Users\…\shim.mjs` loses its backslashes
/// (`C:Users…`) and node finds nothing: there it is
/// `node "C:/Users/…/shim.mjs"`, which Git Bash and cmd both read as one
/// path. Double quotes suffice there because the path is under the user's
/// own profile dir, never anything a repo controls.
pub(crate) fn node_command(shim: &Path) -> String {
    use os_compat::Os;
    match Os::CURRENT {
        Os::Windows => format!("node \"{}\"", Os::Windows.shell_path(shim)),
        Os::Mac | Os::Linux => format!("node '{}'", sh_single_quoted(&shim.display().to_string())),
    }
}

/// `text` as it reads inside POSIX single quotes: each `'` closes the
/// quote, adds an escaped `'` and reopens it.
fn sh_single_quoted(text: &str) -> String {
    text.replace('\'', r"'\''")
}

/// `text` as one POSIX shell word: single-quoted, for the hook commands
/// the agents run through `sh`.
pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", sh_single_quoted(text))
}

/// [`mentions`] for a shim path (`marker`, as `display()` writes it), in
/// every spelling [`node_command`] has used: bare, single-quoted (where a
/// `'` in the path reads `'\''`) and with forward slashes, so hooks written
/// before are replaced rather than kept beside the new one.
pub(crate) fn mentions_shim(haystack: &str, marker: &str) -> bool {
    mentions(haystack, marker)
        || (marker.contains('\\') && haystack.contains(&marker.replace('\\', "/")))
        || (marker.contains('\'') && mentions(haystack, &sh_single_quoted(marker)))
}

/// `tmp.persist(target)`, tolerant of concurrent launches installing the same
/// shim. On Windows, replacing a file another thread is replacing at that
/// instant fails with Access Denied (Unix `rename` just wins or loses): retry
/// briefly, and treat "the target already holds exactly our contents" as done.
pub(crate) fn persist_shim(
    mut tmp: tempfile::NamedTempFile,
    target: &Path,
    contents: &str,
) -> std::io::Result<()> {
    for _ in 0..50 {
        match tmp.persist(target) {
            Ok(_) => return Ok(()),
            Err(e) => {
                if std::fs::read_to_string(target).is_ok_and(|t| t == contents) {
                    return Ok(());
                }
                if e.error.kind() != std::io::ErrorKind::PermissionDenied {
                    return Err(e.error);
                }
                tmp = e.file;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    tmp.persist(target).map(|_| ()).map_err(|e| e.error)
}
