//! Watches worktrees for `.harness/status-tab-<id>.json` and legacy
//! `.harness/status.json` changes and delivers parsed [`AgentStatus`] updates.
//!
//! See `docs/architecture.md` §4.1/§6.2 and `docs/spike2-notes.md` for the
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
/// The root is resolved, `.harness` itself never is: a link there resolves
/// to `<resolved root>/.harness`. Falls back to the path as given when the
/// root cannot be resolved.
fn resolve_harness_dir(root: &Path) -> PathBuf {
    let harness = root.join(".harness");
    let Ok(resolved_root) = root.canonicalize() else {
        return harness;
    };
    match harness.canonicalize() {
        Ok(resolved) if resolved.parent() == Some(resolved_root.as_path()) => resolved,
        _ => resolved_root.join(".harness"),
    }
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
    /// whole folder is refreshed, rather than on every write.
    tracked: Option<Tracked>,
}

/// What git tracks in a `.harness` folder, and what that answer was read
/// for.
struct Tracked {
    /// The index and the `.harness` folder as they were when git was asked.
    stamp: (Option<IndexStamp>, Option<FileId>),
    /// The tracked files in that folder, under the names git has for them.
    paths: Vec<PathBuf>,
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
        // creates it too — whichever side gets there first wins. A link (or
        // a file) there is the checkout's content, not the agents' folder:
        // it is not followed.
        let harness = root.join(".harness");
        match std::fs::symlink_metadata(&harness) {
            Ok(meta) if !meta.is_dir() => {
                return Err(WatchError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{} is not a plain folder", harness.display()),
                )))
            }
            Ok(_) => {}
            Err(_) => std::fs::create_dir_all(&harness)?,
        }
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
        // (and leak the underlying watch) for any symlinked root.
        let harness_dir = resolve_harness_dir(&root);
        let removed = self.registry.lock().unwrap().remove(&harness_dir);
        let Some(removed) = removed else {
            return Err(WatchError::NotWatched(root));
        };
        if let Some(index_dir) = removed.index.as_deref().and_then(Path::parent) {
            if !self.watches_index_dir(index_dir) {
                let _ = self.watcher.unwatch(index_dir);
            }
        }
        self.watcher.unwatch(&harness_dir)?;
        Ok(())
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
/// [`MAX_STATUS_BYTES`] of it.
fn open_status(base: &Path, folder: &OsStr, name: &OsStr) -> Option<(File, Vec<u8>)> {
    let dir = os_compat::private_fs::PrivateDir::open_existing(base, Path::new(folder)).ok()?;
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
/// [`MAX_STATUS_BYTES`] or tracked by git. Asks git each time: for
/// occasional reads, not for every write.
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
    let tracked = tracked_in(root, &root.join(".harness"));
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
/// `GIT_DIR` and the like), read-only, without prompting and without the
/// user's or the repository's config-driven programs (fsmonitor, hooks).
fn git_command(root: &Path) -> Command {
    let mut cmd = os_compat::process::command("git");
    cmd.current_dir(root)
        .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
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
    cmd.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c"])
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

/// The files git tracks in `harness`, `root`'s `.harness` folder, under the
/// names git has for them. These need not match the name `.harness` or a
/// status file name letter for letter: a case-insensitive volume resolves
/// other spellings to the same folder and file, so every file one level
/// inside a top-level dot folder is listed and kept when its folder is
/// `harness` itself. Empty when git says none, or can't say (not a
/// checkout, no git): only a clear answer from git sets a file aside.
fn tracked_in(root: &Path, harness: &Path) -> Vec<PathBuf> {
    let Some(out) = git_output(root, &["ls-files", "-z", "--", ":(glob).*/*"]) else {
        return Vec::new();
    };
    let Some(folder) = path_id(harness) else {
        return Vec::new();
    };
    out.split(|&b| b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| git_path(root, raw))
        .filter(|path| path.parent().and_then(path_id).as_ref() == Some(&folder))
        .collect()
}

/// Whether `file`, open at `path`, is one of `tracked`; `None` when `path`
/// no longer names it (it was replaced after it was opened, so it can't be
/// compared with what the tracked names point at now). When it can't be
/// told apart from them, it counts as one.
fn tracked_state(file: &File, path: &Path, tracked: &[PathBuf]) -> Option<bool> {
    if tracked.is_empty() {
        return Some(false);
    }
    let Some(id) = open_id(file, path) else {
        return Some(true);
    };
    if tracked.iter().any(|p| path_id(p).as_ref() == Some(&id)) {
        return Some(true);
    }
    // Checked last: still the same file here means none of the tracked
    // names pointed at it while they were compared.
    (path_id(path).as_ref() == Some(&id)).then_some(false)
}

/// What tells one file or folder apart from every other, whatever name it
/// is reached by.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = PathBuf;

/// The identity of what is at `path` (a link there is not followed on unix).
#[cfg(unix)]
fn path_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}
#[cfg(not(unix))]
fn path_id(path: &Path) -> Option<FileId> {
    path.canonicalize().ok()
}

/// The identity of `file`, opened at `path`.
#[cfg(unix)]
fn open_id(file: &File, _path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}
#[cfg(not(unix))]
fn open_id(_file: &File, path: &Path) -> Option<FileId> {
    path_id(path)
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
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| status_tab(&entry.path()).flatten()),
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
    fn is_tracked(&mut self, dir: &Path, file: &File, path: &Path) -> Option<bool> {
        let stamp = (self.index.as_deref().and_then(index_stamp), path_id(dir));
        if self.tracked.as_ref().map(|t| &t.stamp) != Some(&stamp) {
            let paths = tracked_in(&self.worktree_root, dir);
            self.tracked = Some(Tracked { stamp, paths });
        }
        let tracked = self.tracked.as_ref().map_or(&[][..], |t| &t.paths[..]);
        tracked_state(file, path, tracked)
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

        let mut names: Vec<_> = tracked_in(root, &harness)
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
}
