//! Watches worktrees for `.harness/status-tab-<id>.json` and legacy
//! `.harness/status.json` changes and delivers parsed [`AgentStatus`] updates.
//!
//! See `docs/architecture.md` §4.1/§6.2 and `docs/archive/spike2-notes.md` for the
//! frozen `status.json` schema:
//!
//! ```json
//! {
//!   "state": "running" | "waiting" | "idle",
//!   "timestamp": "<ISO-8601>",
//!   "sessionFile": "<absolute path>" | null,
//!   "tool": { "name": "Edit", "id": "toolu_…", "input": { … } } | null
//! }
//! ```
//!
//! Robustness rules:
//! - file missing            -> [`AgentState::Unknown`] (UI renders as idle/hidden)
//! - malformed JSON          -> skipped; the last good status is kept
//! - unrecognized `state`    -> [`AgentState::Unknown`] (forward compatibility)
//! - atomic rename writes    -> we watch the `.harness` *directory*, not the
//!   file inode, so temp-file + rename (the extension's write strategy) is seen
//! - not a regular file, or one git tracks -> read as missing: a status file
//!   is written by the agent at run time, never part of the checkout. "Tracked"
//!   means git tracks the same file under any name the volume resolves to it
//!   (another case on a case-insensitive volume), and the answer is asked
//!   again whenever git's index changes
//! - a `.harness` git records as a submodule, or one holding a repository of
//!   its own -> nothing in it is read: its files come from a checkout
//! - git can't say what it tracks in a checkout -> status files read as
//!   missing, and git is asked again at the next read
//! - a `.harness` that is a link -> not followed: never watched, never read

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crossbeam_channel::{unbounded, Receiver, Sender};
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use os_compat::fs::FileId;
use serde::Deserialize;

/// Agent lifecycle state as surfaced in the sidebar pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Running,
    Waiting,
    Idle,
    /// No status file yet, or a `state` string this build doesn't know.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for AgentState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AgentState::Running => "running",
            AgentState::Waiting => "waiting",
            AgentState::Idle => "idle",
            AgentState::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// Parsed contents of a worktree status file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub state: AgentState,
    /// A tagged copy of the per-tab status may also be written to status.json
    /// for existing readers of that file.
    #[serde(default)]
    pub tab_id: Option<u64>,
    /// Which agent wrote this file. Legacy files may use the worktree default.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub session_file: Option<String>,
    /// The tool the agent is about to run, when its hook reports one (Claude
    /// Code's PreToolUse). Absent for every other writer.
    #[serde(default)]
    pub tool: Option<ToolCall>,
}

/// A tool call an agent announced before running it. `input` holds only a few
/// short fields (path, command head, search pattern), never file contents.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub input: serde_json::Value,
}

impl AgentStatus {
    /// The status used when no status file exists (yet).
    pub fn unknown() -> Self {
        AgentStatus {
            state: AgentState::Unknown,
            tab_id: None,
            agent: None,
            timestamp: None,
            session_file: None,
            tool: None,
        }
    }
}

/// A status update for one tab or a worktree's legacy status file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEvent {
    pub worktree_root: PathBuf,
    pub tab_id: Option<u64>,
    pub status: AgentStatus,
}

pub fn status_path(root: &Path, tab_id: Option<u64>) -> PathBuf {
    root.join(".harness").join(status_filename(tab_id))
}

fn status_filename(tab_id: Option<u64>) -> String {
    tab_id.map_or_else(
        || "status.json".into(),
        |id| format!("status-tab-{id}.json"),
    )
}

fn status_tab(path: &Path) -> Option<Option<u64>> {
    let name = path.file_name()?.to_str()?;
    if name == "status.json" {
        return Some(None);
    }
    let id = name
        .strip_prefix("status-tab-")?
        .strip_suffix(".json")?
        .parse()
        .ok()?;
    (status_filename(Some(id)) == name).then_some(Some(id))
}

#[derive(Debug)]
pub enum WatchError {
    Io(std::io::Error),
    Notify(notify::Error),
    /// `watch()` called for a root that is already watched.
    AlreadyWatched(PathBuf),
    /// `unwatch()` called for a root that is not watched.
    NotWatched(PathBuf),
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WatchError::Io(e) => write!(f, "io error: {e}"),
            WatchError::Notify(e) => write!(f, "watch error: {e}"),
            WatchError::AlreadyWatched(p) => write!(f, "already watching {}", p.display()),
            WatchError::NotWatched(p) => write!(f, "not watching {}", p.display()),
        }
    }
}

impl std::error::Error for WatchError {}

impl From<std::io::Error> for WatchError {
    fn from(e: std::io::Error) -> Self {
        WatchError::Io(e)
    }
}

impl From<notify::Error> for WatchError {
    fn from(e: notify::Error) -> Self {
        WatchError::Notify(e)
    }
}

/// Resolve `root`'s `.harness` directory to the form the notify backend
/// reports.
///
/// macOS's FSEvents backend emits **canonicalized** paths, so an event for a
/// worktree under `/var/...` arrives as `/private/var/...`. Routing events by
/// prefix against the caller-supplied path therefore matched nothing whenever
/// any component was a symlink. We canonicalize once, at `watch()` time, and
/// use the result both as the path handed to notify (so the Linux/inotify
/// backend echoes the same prefix back) and as the registry key.
///
/// The root is resolved, `.harness` itself never is: a link there (to a
/// folder beside it too) resolves to `<resolved root>/.harness`. Its own
/// spelling on disk is used only when the resolved path names the very
/// folder `.harness` is, so a link swapped in meanwhile is not followed.
/// Falls back to the path as given when the root cannot be resolved.
fn resolve_harness_dir(root: &Path) -> PathBuf {
    let harness = root.join(".harness");
    let Ok(resolved_root) = root.canonicalize() else {
        return harness;
    };
    let plain = std::fs::symlink_metadata(&harness).is_ok_and(|meta| meta.is_dir());
    if plain {
        if let Ok(resolved) = harness.canonicalize() {
            let id = path_id(&resolved);
            if resolved.parent() == Some(resolved_root.as_path())
                && id.is_some()
                && id == path_id(&harness)
            {
                return resolved;
            }
        }
    }
    resolved_root.join(".harness")
}

struct WatchEntry {
    /// The root **as the caller passed it**. Events are reported under this
    /// path so callers can match against their own keys; the registry key is
    /// the resolved form and is an implementation detail.
    worktree_root: PathBuf,
    /// Last status delivered on the channel; used to suppress duplicate
    /// deliveries when the OS reports several events per atomic write.
    last_emitted: HashMap<Option<u64>, AgentStatus>,
    /// Where git keeps this checkout's index (its folder resolved), asked
    /// once at `watch()`; `None` when git couldn't say. Its folder is
    /// watched too, so a change to what git tracks (a checkout that brings
    /// in a status file, which git writes before its index) is seen without
    /// waiting for the next write in `.harness`.
    index: Option<PathBuf>,
    /// The files git tracks in `.harness`, asked when a status file is first
    /// found and again whenever the index or the folder changes, or the
    /// whole folder is refreshed, rather than on every write. Only an
    /// answer from git is kept: when git fails it is asked again.
    tracked: Option<Tracked>,
}

/// What git tracks in a `.harness` folder, and what that answer was read
/// for.
struct Tracked {
    /// The index and the `.harness` folder as they were when git was asked.
    stamp: (Option<IndexStamp>, Option<FileId>),
    /// What git tracks in that folder.
    files: TrackedFiles,
}

/// What git tracks in a `.harness` folder.
#[derive(Debug, PartialEq)]
enum TrackedFiles {
    /// These files, under the names git has for them.
    Files(Vec<PathBuf>),
    /// Everything in it: git records the folder itself (a submodule), so
    /// the files in it are not listed one by one.
    All,
}

type Registry = Arc<Mutex<HashMap<PathBuf, WatchEntry>>>;

/// Watches worktree roots for tab and legacy status changes in `.harness`.
///
/// ```no_run
/// use status_watch::StatusWatcher;
/// let (mut watcher, rx) = StatusWatcher::new().unwrap();
/// watcher.watch("/path/to/worktree").unwrap();
/// for event in rx {
///     println!("{:?} -> {:?}", event.worktree_root, event.status.state);
/// }
/// ```
pub struct StatusWatcher {
    watcher: RecommendedWatcher,
    registry: Registry,
    tx: Sender<StatusEvent>,
}

impl StatusWatcher {
    /// Create a watcher and the receiver its events are delivered on.
    pub fn new() -> Result<(Self, Receiver<StatusEvent>), WatchError> {
        let (tx, rx) = unbounded::<StatusEvent>();
        let registry: Registry = Arc::new(Mutex::new(HashMap::new()));

        let cb_registry = Arc::clone(&registry);
        let cb_tx = tx.clone();
        let watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let event = match res {
                Ok(event) => event,
                Err(_) => return, // transient backend error; next event re-syncs
            };
            handle_fs_event(&cb_registry, &cb_tx, &event);
        })?;

        Ok((
            StatusWatcher {
                watcher,
                registry,
                tx,
            },
            rx,
        ))
    }

    /// Start watching `worktree_root`. Creates `.harness/` if it does not
    /// exist yet (the directory must exist to be watched; the pi extension
    /// creates it too — whichever side gets there first wins). Immediately
    /// delivers the current status (or `Unknown` if no file) on the channel.
    ///
    /// A missing `worktree_root` is an error and is never created: a worktree
    /// removed while its row is still listed must stay gone, or the empty
    /// folder left behind blocks deleting it.
    pub fn watch(&mut self, worktree_root: impl AsRef<Path>) -> Result<(), WatchError> {
        let root = worktree_root.as_ref().to_path_buf();
        if !root.is_dir() {
            return Err(WatchError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is not a folder", root.display()),
            )));
        }
        // Must exist before it can be resolved or watched. The pi extension
        // creates it too; whichever side gets there first wins. A link (or
        // a file) there is the checkout's content, not the agents' folder:
        // it is not followed. The root itself is never made.
        os_compat::private_fs::PrivateDir::open_existing(&root, Path::new(""))?
            .subdir(".harness")?;
        let harness_dir = resolve_harness_dir(&root);

        {
            let registry = self.registry.lock().unwrap();
            if registry.contains_key(&harness_dir) {
                return Err(WatchError::AlreadyWatched(root));
            }
        }

        // Watch the directory (not the file): atomic temp+rename replaces the
        // inode, which would silently detach a file-level watch.
        // On Linux, watch() waits for the same thread that delivers callbacks.
        // Let those callbacks acquire the registry lock while it registers.
        self.watcher
            .watch(&harness_dir, RecursiveMode::NonRecursive)?;
        let index = index_path(&root);
        if let Some(index_dir) = index.as_deref().and_then(Path::parent) {
            if !self.watches_index_dir(index_dir) {
                // Best effort: without it, a change in what git tracks is
                // still seen at the next write in `.harness`.
                let _ = self.watcher.watch(index_dir, RecursiveMode::NonRecursive);
            }
        }
        let mut registry = self.registry.lock().unwrap();
        let mut entry = WatchEntry {
            worktree_root: root,
            last_emitted: HashMap::new(),
            index,
            tracked: None,
        };
        entry.refresh_dir(&harness_dir, &self.tx);
        registry.insert(harness_dir, entry);
        Ok(())
    }

    /// Stop watching `worktree_root`.
    pub fn unwatch(&mut self, worktree_root: impl AsRef<Path>) -> Result<(), WatchError> {
        let root = worktree_root.as_ref().to_path_buf();
        // Resolve the same way `watch` did, or we would fail to find the entry
        // (and leak the underlying watch) for any symlinked root. When
        // `.harness` has changed since (removed, or a link now), that finds
        // nothing: the entry watched under this root is removed instead.
        let resolved = resolve_harness_dir(&root);
        let removed = {
            let mut registry = self.registry.lock().unwrap();
            let key = if registry.contains_key(&resolved) {
                Some(resolved)
            } else {
                registry
                    .iter()
                    .find(|(_, entry)| entry.worktree_root == root)
                    .map(|(dir, _)| dir.clone())
            };
            key.and_then(|dir| registry.remove(&dir).map(|entry| (dir, entry)))
        };
        let Some((harness_dir, removed)) = removed else {
            return Err(WatchError::NotWatched(root));
        };
        if let Some(index_dir) = removed.index.as_deref().and_then(Path::parent) {
            if !self.watches_index_dir(index_dir) {
                let _ = self.watcher.unwatch(index_dir);
            }
        }
        match self.watcher.unwatch(&harness_dir) {
            // The backend dropped it already: the folder is gone.
            Err(e) if matches!(e.kind, notify::ErrorKind::WatchNotFound) => Ok(()),
            other => Ok(other?),
        }
    }

    /// Whether a watched root's index sits in `dir` (so `dir` is watched).
    fn watches_index_dir(&self, dir: &Path) -> bool {
        self.registry
            .lock()
            .unwrap()
            .values()
            .any(|e| e.index.as_deref().and_then(Path::parent) == Some(dir))
    }

    /// Currently watched worktree roots.
    pub fn watched(&self) -> Vec<PathBuf> {
        self.registry
            .lock()
            .unwrap()
            .values()
            .map(|e| e.worktree_root.clone())
            .collect()
    }
}

/// Result of attempting to read a status file.
enum ReadOutcome {
    Parsed(AgentStatus),
    Missing,
    Malformed,
    /// Replaced while it was read: the event for the new file follows.
    Replaced,
}

/// A status file is a few hundred bytes; anything past this is not one.
const MAX_STATUS_BYTES: u64 = 256 * 1024;

/// The status file `name` in the folder `folder` of `base`, opened without
/// following a link at the folder or the file and only if it is a plain
/// file (a pipe or device is refused at once), with up to one byte past
/// [`MAX_STATUS_BYTES`] of it. `None` in a folder holding a repository of
/// its own (a submodule's checkout): its files come from that repository.
fn open_status(base: &Path, folder: &OsStr, name: &OsStr) -> Option<(File, Vec<u8>)> {
    let dir = os_compat::private_fs::PrivateDir::open_existing(base, Path::new(folder)).ok()?;
    if dir.exists(".git") {
        return None;
    }
    let file = dir.open_read(name).ok()?;
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_STATUS_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some((file, bytes))
}

/// The bytes of `root`'s status file for `tab_id`, for a reader outside the
/// watcher, by the watcher's rules: `None` when it is missing, not a
/// regular file, reached through a linked `.harness`, over
/// [`MAX_STATUS_BYTES`], tracked by git or in a checkout where git can't
/// say what it tracks. Asks git each time: for occasional reads, not for
/// every write.
pub fn read_status_file(root: &Path, tab_id: Option<u64>) -> Option<Vec<u8>> {
    read_status_file_once(root, tab_id, true)
}

fn read_status_file_once(root: &Path, tab_id: Option<u64>, again: bool) -> Option<Vec<u8>> {
    let name = status_filename(tab_id);
    let (file, bytes) = open_status(root, OsStr::new(".harness"), OsStr::new(&name))?;
    if bytes.len() as u64 > MAX_STATUS_BYTES {
        return None;
    }
    let path = status_path(root, tab_id);
    let tracked = tracked_in(root, &root.join(".harness"))?;
    match tracked_state(&file, &path, &tracked) {
        Some(false) => Some(bytes),
        // Read again once if it was replaced meanwhile: the new file is
        // the current status.
        None if again => read_status_file_once(root, tab_id, false),
        _ => None,
    }
}

/// The device that discards what is written and reads as empty.
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";

/// `git` run in `root` on the repository found from there (no inherited
/// `GIT_DIR` and the like), read-only, without prompting, without fetching
/// and without the user's or the repository's config-driven programs
/// (fsmonitor, hooks). A checkout another user owns is read too: git's
/// ownership check guards against running such programs, which are off
/// here, and without it git gives no answer at all.
fn git_command(root: &Path) -> Command {
    let mut cmd = os_compat::process::command("git");
    cmd.current_dir(root)
        .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        cmd.env_remove(var);
    }
    cmd.args(["--no-optional-locks", "-c", "safe.directory=*"])
        .args(["-c", "core.fsmonitor=false", "-c"])
        .arg(format!("core.hooksPath={NULL_DEVICE}"))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

/// The output of `git <args>` in `root`, when git succeeds.
fn git_output(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    git_command(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

/// A path git printed (relative to `root`), as the bytes it gave.
fn git_path(root: &Path, raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    let rel = PathBuf::from(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(raw));
    #[cfg(not(unix))]
    let rel = PathBuf::from(String::from_utf8_lossy(raw).into_owned());
    root.join(rel)
}

/// What git tracks in `harness`, `root`'s `.harness` folder: the files,
/// under the names git has for them, or all of it when git records the
/// folder itself (a submodule, whose files git does not list here). These
/// need not match the name `.harness` or a status file name letter for
/// letter: a case-insensitive volume resolves other spellings to the same
/// folder and file, so every top-level dot entry and every file one level
/// inside a top-level dot folder is listed, and kept when it is `harness`
/// or in it. No files when git can't say outside a checkout (none there,
/// or no git); `None` when it can't say in one (`root` has `.git`), so
/// nothing there is read until git answers.
fn tracked_in(root: &Path, harness: &Path) -> Option<TrackedFiles> {
    let args = [
        "ls-files",
        "-z",
        "--stage",
        "--",
        ":(glob).*",
        ":(glob).*/*",
    ];
    let Some(out) = git_output(root, &args) else {
        return (!is_checkout(root)).then(|| TrackedFiles::Files(Vec::new()));
    };
    let Some(folder) = path_id(harness) else {
        return Some(TrackedFiles::Files(Vec::new()));
    };
    let mut files = Vec::new();
    // Each entry is `<mode> <object> <stage>\t<path>`.
    for entry in out.split(|&b| b == 0) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let path = git_path(root, &entry[tab + 1..]);
        if path_id(&path).as_ref() == Some(&folder) {
            return Some(TrackedFiles::All);
        }
        if path.parent().and_then(path_id).as_ref() == Some(&folder) {
            files.push(path);
        }
    }
    Some(TrackedFiles::Files(files))
}

/// Whether `root` is a checkout: it has `.git` (a folder, or a file in a
/// linked worktree).
fn is_checkout(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(".git")).is_ok()
}

/// Whether `file`, open at `path`, is one of `tracked`; `None` when `path`
/// no longer names it (it was replaced after it was opened, so it can't be
/// compared with what the tracked names point at now). When it can't be
/// told apart from them, it counts as one.
fn tracked_state(file: &File, path: &Path, tracked: &TrackedFiles) -> Option<bool> {
    let tracked = match tracked {
        TrackedFiles::All => return Some(true),
        TrackedFiles::Files(paths) if paths.is_empty() => return Some(false),
        TrackedFiles::Files(paths) => paths,
    };
    let Ok(id) = FileId::of(file) else {
        return Some(true);
    };
    if tracked.iter().any(|p| path_id(p).as_ref() == Some(&id)) {
        return Some(true);
    }
    // Checked last: still the same file here means none of the tracked
    // names pointed at it while they were compared.
    (path_id(path).as_ref() == Some(&id)).then_some(false)
}

/// The identity of what is at `path` (a link there is not followed).
fn path_id(path: &Path) -> Option<FileId> {
    FileId::at(path).ok()
}

/// Where git keeps `root`'s index, its folder resolved the way
/// [`resolve_harness_dir`] resolves `.harness`, so events for it match.
fn index_path(root: &Path) -> Option<PathBuf> {
    let out = git_output(root, &["rev-parse", "--git-path", "index"])?;
    let text = String::from_utf8(out).ok()?;
    let path = root.join(text.trim_end_matches(['\n', '\r']));
    let dir = path.parent()?.canonicalize().ok()?;
    Some(dir.join(path.file_name()?))
}

/// Size, modification time and identity of git's index: any change to it
/// rewrites the file, so a different stamp means git may track other files.
type IndexStamp = (u64, Option<SystemTime>, Option<FileId>);

fn index_stamp(index: &Path) -> Option<IndexStamp> {
    let meta = std::fs::metadata(index).ok()?;
    Some((meta.len(), meta.modified().ok(), path_id(index)))
}

/// The names in the folder `dir`, listed without following a link at it;
/// none when it can't be opened so.
fn names_in(dir: &Path) -> Vec<std::ffi::OsString> {
    let (Some(base), Some(folder)) = (dir.parent(), dir.file_name()) else {
        return Vec::new();
    };
    os_compat::private_fs::PrivateDir::open_existing(base, Path::new(folder))
        .and_then(|dir| dir.names())
        .unwrap_or_default()
}

fn handle_fs_event(registry: &Registry, tx: &Sender<StatusEvent>, event: &Event) {
    // inotify reports our own reads as access events. Reading again in response
    // keeps its event loop busy, so only handle access events that close a write.
    if matches!(event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
    {
        return;
    }
    let mut registry = registry.lock().unwrap();
    if event.paths.is_empty() {
        for (dir, entry) in registry.iter_mut() {
            entry.refresh_dir(dir, tx);
        }
        return;
    }
    for path in &event.paths {
        if let Some(entry) = registry.get_mut(path) {
            entry.refresh_dir(path, tx);
        } else if let Some((entry, tab_id)) = path
            .parent()
            .and_then(|dir| registry.get_mut(dir))
            .zip(status_tab(path))
        {
            entry.refresh_file(path, tab_id, tx);
        } else {
            // A checkout's index: what git tracks may have changed.
            for (dir, entry) in registry.iter_mut() {
                if entry.index.as_deref() == Some(path.as_path()) {
                    entry.reread_dir(dir, tx);
                }
            }
        }
    }
}

impl WatchEntry {
    fn refresh_dir(&mut self, dir: &Path, tx: &Sender<StatusEvent>) {
        self.tracked = None;
        self.reread_dir(dir, tx);
    }

    /// Read every status file in `dir` again, asking git again only if its
    /// index or the folder changed.
    fn reread_dir(&mut self, dir: &Path, tx: &Sender<StatusEvent>) {
        let mut tabs: Vec<_> = self.last_emitted.keys().filter_map(|&id| id).collect();
        tabs.extend(
            names_in(dir)
                .into_iter()
                .filter_map(|name| status_tab(Path::new(&name)).flatten()),
        );
        tabs.sort_unstable();
        tabs.dedup();
        self.refresh_file(&dir.join("status.json"), None, tx);
        for id in tabs {
            self.refresh_file(&dir.join(status_filename(Some(id))), Some(id), tx);
        }
    }

    /// Whether git tracks `file`, the status file open at `path` in `dir`,
    /// as [`tracked_state`] answers. The stamp is taken before git is asked,
    /// so an index written while git answers is asked about again next time.
    /// When git can't answer, the file counts as tracked and nothing is
    /// kept, so git is asked again next time. Nor is an answer kept while
    /// git can't name a checkout's index: no change to it would be seen.
    fn is_tracked(&mut self, dir: &Path, file: &File, path: &Path) -> Option<bool> {
        let checkout = is_checkout(&self.worktree_root);
        if self.index.is_none() && checkout {
            self.index = index_path(&self.worktree_root);
        }
        let stamp = (self.index.as_deref().and_then(index_stamp), path_id(dir));
        if self.tracked.as_ref().map(|t| &t.stamp) != Some(&stamp) {
            self.tracked = None;
            let Some(files) = tracked_in(&self.worktree_root, dir) else {
                return Some(true);
            };
            if self.index.is_none() && checkout {
                return tracked_state(file, path, &files);
            }
            self.tracked = Some(Tracked { stamp, files });
        }
        let tracked = self.tracked.as_ref()?;
        tracked_state(file, path, &tracked.files)
    }

    /// The status file at `path`, a file in this entry's `.harness` folder,
    /// by the rules in the crate docs.
    fn read_status(&mut self, path: &Path) -> ReadOutcome {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return ReadOutcome::Missing;
        };
        let (Some(base), Some(folder)) = (dir.parent(), dir.file_name()) else {
            return ReadOutcome::Missing;
        };
        let Some((file, bytes)) = open_status(base, folder, name) else {
            return ReadOutcome::Missing;
        };
        match self.is_tracked(dir, &file, path) {
            Some(false) => {}
            Some(true) => return ReadOutcome::Missing,
            None => return ReadOutcome::Replaced,
        }
        if bytes.len() as u64 > MAX_STATUS_BYTES {
            return ReadOutcome::Malformed;
        }
        match serde_json::from_slice::<AgentStatus>(&bytes) {
            Ok(status) => ReadOutcome::Parsed(status),
            Err(_) => ReadOutcome::Malformed,
        }
    }

    fn refresh_file(&mut self, path: &Path, tab_id: Option<u64>, tx: &Sender<StatusEvent>) {
        let outcome = self.read_status(path);
        let (status, keep) = match outcome {
            // The tagged status.json mirrors a dedicated tab file. Publishing
            // both would count that tab twice and repeat notifications.
            // A tagged status.json is a mirror of a tab file. If an untagged
            // status was already delivered, dropping the mirror leaves that
            // legacy record in place, so a later Idle on the tab file does
            // not clear the root's Running.
            ReadOutcome::Parsed(s) if tab_id.is_none() && s.tab_id.is_some() => {
                if self
                    .last_emitted
                    .get(&None)
                    .is_some_and(|previous| previous.state != AgentState::Unknown)
                {
                    self.last_emitted.insert(None, AgentStatus::unknown());
                    let _ = tx.send(StatusEvent {
                        worktree_root: self.worktree_root.clone(),
                        tab_id: None,
                        status: AgentStatus::unknown(),
                    });
                }
                return;
            }
            ReadOutcome::Parsed(s) => (s, true),
            ReadOutcome::Missing
                if tab_id.is_some() && self.last_emitted.remove(&tab_id).is_none() =>
            {
                return
            }
            ReadOutcome::Missing => (AgentStatus::unknown(), tab_id.is_none()),
            ReadOutcome::Malformed
                if tab_id.is_none() && !self.last_emitted.contains_key(&None) =>
            {
                (AgentStatus::unknown(), true)
            }
            ReadOutcome::Malformed | ReadOutcome::Replaced => return,
        };
        if self.last_emitted.get(&tab_id) == Some(&status) {
            return;
        }
        if keep {
            self.last_emitted.insert(tab_id, status.clone());
        }
        let _ = tx.send(StatusEvent {
            worktree_root: self.worktree_root.clone(),
            tab_id,
            status,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `git` in `dir` with no user or system config.
    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn tracked_files_are_listed_whatever_their_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let harness = root.join(".harness");
        std::fs::create_dir_all(&harness).unwrap();
        std::fs::create_dir_all(root.join(".github")).unwrap();
        std::fs::write(harness.join("Status.json"), "{}").unwrap();
        std::fs::write(harness.join("STATUS-TAB-2.JSON"), "{}").unwrap();
        std::fs::write(root.join(".github").join("status.json"), "{}").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "-f", "."]);
        git(root, &["commit", "-q", "-m", "init"]);

        let Some(TrackedFiles::Files(paths)) = tracked_in(root, &harness) else {
            panic!("git lists the files");
        };
        let mut names: Vec<_> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["STATUS-TAB-2.JSON", "Status.json"]);
    }

    #[test]
    fn git_runs_on_the_checkout_without_prompts_or_hooks() {
        let cmd = git_command(Path::new("."));
        let envs: HashMap<_, _> = cmd.get_envs().collect();
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
        ] {
            assert_eq!(envs.get(OsStr::new(var)), Some(&None), "{var} is cleared");
        }
        assert_eq!(
            envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsStr::new("0")))
        );
        let hooks = format!("core.hooksPath={NULL_DEVICE}");
        assert!(cmd.get_args().any(|a| a == hooks.as_str()));
    }

    #[test]
    fn git_answers_for_a_checkout_another_user_owns() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        // Git's own switch for its ownership check, as on a checkout made
        // by another user.
        let ok = git_command(dir.path())
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .args(["ls-files"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    #[cfg(unix)]
    #[test]
    fn a_harness_link_to_a_sibling_folder_is_not_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join(".harness")).unwrap();
        assert_eq!(
            resolve_harness_dir(root),
            root.canonicalize().unwrap().join(".harness")
        );
    }

    #[test]
    fn a_failed_git_answer_reads_as_tracked_and_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let harness = root.join(".harness");
        git(root, &["init", "-q"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        std::fs::create_dir_all(&harness).unwrap();
        let path = harness.join("status.json");
        std::fs::write(&path, r#"{"state":"waiting"}"#).unwrap();
        let mut entry = WatchEntry {
            worktree_root: root.to_path_buf(),
            last_emitted: HashMap::new(),
            index: index_path(root),
            tracked: None,
        };
        assert!(entry.index.is_some());

        // Git fails without its index changing.
        let head = root.join(".git").join("HEAD");
        let saved = std::fs::read(&head).unwrap();
        std::fs::write(&head, "not a ref").unwrap();
        assert!(matches!(entry.read_status(&path), ReadOutcome::Missing));
        assert!(entry.tracked.is_none(), "a failed answer is not kept");

        std::fs::write(&head, saved).unwrap();
        assert!(matches!(entry.read_status(&path), ReadOutcome::Parsed(_)));
    }

    #[test]
    fn a_file_replaced_after_it_was_opened_is_not_told_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        std::fs::write(&path, r#"{"state":"running"}"#).unwrap();
        let opened = File::open(&path).unwrap();
        // The tracked name is gone while it is compared, as on Windows for
        // a moment while a rename puts another file there.
        let tracked = TrackedFiles::Files(vec![dir.path().join("gone.json")]);
        assert_eq!(tracked_state(&opened, &path, &tracked), Some(false));

        let new = dir.path().join("new.json");
        std::fs::write(&new, r#"{"state":"waiting"}"#).unwrap();
        std::fs::rename(&new, &path).unwrap();
        assert_eq!(tracked_state(&opened, &path, &tracked), None);
    }

    #[test]
    fn an_index_git_could_not_name_at_watch_is_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let harness = root.join(".harness");
        git(root, &["init", "-q"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        std::fs::create_dir_all(&harness).unwrap();
        let path = harness.join("status.json");
        std::fs::write(&path, r#"{"state":"waiting"}"#).unwrap();

        // Git fails while the watch starts.
        let head = root.join(".git").join("HEAD");
        let saved = std::fs::read(&head).unwrap();
        std::fs::write(&head, "not a ref").unwrap();
        let mut entry = WatchEntry {
            worktree_root: root.to_path_buf(),
            last_emitted: HashMap::new(),
            index: index_path(root),
            tracked: None,
        };
        assert!(entry.index.is_none());
        std::fs::write(&head, saved).unwrap();
        assert!(matches!(entry.read_status(&path), ReadOutcome::Parsed(_)));

        // Git starts tracking it: the change to the index is seen.
        git(root, &["add", "-f", ".harness/status.json"]);
        assert!(matches!(entry.read_status(&path), ReadOutcome::Missing));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_lists_no_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("real")).unwrap();
        std::fs::write(root.join("real").join("status-tab-9.json"), "{}").unwrap();
        std::os::unix::fs::symlink("real", root.join(".harness")).unwrap();
        assert!(names_in(&root.join(".harness")).is_empty());
        assert_eq!(names_in(&root.join("real")), ["status-tab-9.json"]);
    }
}
