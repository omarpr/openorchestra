//! Pre-accepting an agent's folder-trust prompt for a factory worktree,
//! under an `unattended` workflow only.
//!
//! An unattended stage's agent must not stop on its folder-trust prompt, so
//! before the agent starts the app records the worktree as trusted in the
//! agent's own config:
//! - Claude Code: `projects[<worktree>].hasTrustDialogAccepted = true` in
//!   `.claude.json` (in `$CLAUDE_CONFIG_DIR`, else the home folder). Its
//!   one-time bypass warning is accepted per launch instead, by the
//!   `--settings` flag in its unattended args: the owner's
//!   `~/.claude/settings.json` is never written.
//! - Codex: `[projects."<worktree>"] trust_level = "trusted"` in
//!   `config.toml` (in `$CODEX_HOME`, else `~/.codex`). A folder the owner
//!   marked `untrusted` stays so: the prompt then parks the run.
//! - Kimi: a file `workspace-trust/wd_<name>_<hash>` holding
//!   `{"root":…,"trustedAt":…}` (in `$KIMI_CODE_HOME`, else `~/.kimi-code`),
//!   named as Kimi names it ([`agent_runtime::kimi_trust_file_name`]),
//!   written only when absent. Kimi 2.9.0 keys a linked worktree by its main
//!   checkout instead, so there the launch's `KIMI_CODE_TRUST_WORKSPACE`
//!   does the work; the file covers a Kimi that keys the folder itself.
//!
//! What the app adds is taken back: each entry it wrote (not one the owner
//! already had) is listed in a ledger ([`pretrust_ledger`]), and once that
//! worktree is gone (the task archived or deleted) [`sweep`] marks the
//! folder untrusted again, so whatever later takes its path is not
//! pre-trusted.
//!
//! These files belong to the owner, so every write is careful: read, change
//! only those keys, write a temp file beside it, rename. Every other value
//! keeps its exact text. A file that will not parse is left alone: the agent
//! then shows its prompt and the run parks, rather than risk the config.
//!
//! A running Claude Code rewrites `.claude.json` often. It takes a lock on
//! `<config>.lock` and checks for stale writes itself; the app does not join
//! that lock, whose protocol is not confirmed. Instead, just before the
//! rename it checks the file's size and modified time against what it read,
//! and when the file changed it reads and applies the change again, up to
//! three times. A file that keeps changing is left alone.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_runtime::AgentKind;
use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::value::RawValue;

/// Where each agent keeps the config `trust_worktree` edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentHomes {
    /// The folder holding Claude Code's `.claude.json`.
    claude: PathBuf,
    /// Codex's home, holding its `config.toml`.
    codex: PathBuf,
    /// Kimi's home, holding its `workspace-trust/` store.
    kimi: PathBuf,
}

impl AgentHomes {
    /// The agents' default folders under `home`.
    pub(crate) fn under(home: &Path) -> Self {
        AgentHomes {
            claude: home.to_path_buf(),
            codex: home.join(".codex"),
            kimi: home.join(".kimi-code"),
        }
    }

    /// The folders the agents themselves use: `$CLAUDE_CONFIG_DIR`,
    /// `$CODEX_HOME` and `$KIMI_CODE_HOME` when set, else the defaults under the home folder
    /// ([`crate::platform::home_vars`]: `%USERPROFILE%` first on Windows,
    /// `$HOME` elsewhere). `None` when one cannot be found.
    pub(crate) fn from_env() -> Option<Self> {
        Self::from_vars(crate::platform::home_vars(crate::platform::OS), &|name| {
            std::env::var_os(name)
        })
    }

    fn from_vars(home_vars: [&str; 2], var: &dyn Fn(&str) -> Option<OsString>) -> Option<Self> {
        let set = |name: &str| {
            var(name)
                .filter(|v| !v.to_string_lossy().trim().is_empty())
                .map(PathBuf::from)
        };
        let defaults = set(home_vars[0])
            .or_else(|| set(home_vars[1]))
            .map(|home| Self::under(&home));
        Some(AgentHomes {
            claude: set("CLAUDE_CONFIG_DIR")
                .or_else(|| defaults.as_ref().map(|d| d.claude.clone()))?,
            codex: set("CODEX_HOME").or_else(|| defaults.as_ref().map(|d| d.codex.clone()))?,
            kimi: set(agent_runtime::KIMI_HOME_ENV).or_else(|| defaults.map(|d| d.kimi))?,
        })
    }
}

/// Record `worktree` as trusted in `kind`'s own config under `homes`.
/// `Ok(false)` when it was left alone: the config would not parse, kept
/// changing under the edit, or (Codex) marks the folder untrusted. `Ok(true)`
/// when the entry is in place (or `kind` has nothing to record). `Err` when a
/// config could not be read or written.
/// An entry the app writes is listed in `ledger` (when given), to be taken
/// back by [`sweep`].
pub(crate) fn trust_worktree(
    kind: &AgentKind,
    homes: &AgentHomes,
    worktree: &Path,
    ledger: Option<&Path>,
) -> Result<bool, String> {
    trust_worktree_with(kind, homes, worktree, ledger, &mut || {})
}

/// [`trust_worktree`], calling `before_rename` between writing the temp file
/// and checking the config is unchanged (a seam for tests).
fn trust_worktree_with(
    kind: &AgentKind,
    homes: &AgentHomes,
    worktree: &Path,
    ledger: Option<&Path>,
    before_rename: &mut dyn FnMut(),
) -> Result<bool, String> {
    // The agents key a folder by its real path (`process.cwd()` and
    // Codex's resolved cwd both are).
    let key = real_path(worktree).to_string_lossy().into_owned();
    // Two stages launching at once would each read the file before the
    // other's rename and drop one entry.
    let _one_at_a_time = TRUST_WRITES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Whether the last edit tried wrote the entry (not found it in place).
    let wrote = std::cell::Cell::new(false);
    let noting = |change: Option<Option<String>>| {
        wrote.set(matches!(change, Some(Some(_))));
        change
    };
    let done = match kind {
        AgentKind::ClaudeCode => edit_config(
            &homes.claude.join(".claude.json"),
            &|text| {
                noting(set_json_true(
                    text.unwrap_or("{}"),
                    &["projects", &key],
                    "hasTrustDialogAccepted",
                ))
            },
            before_rename,
        ),
        AgentKind::Codex => edit_config(
            &homes.codex.join("config.toml"),
            &|text| noting(trust_in_codex(text.unwrap_or(""), &key)),
            before_rename,
        ),
        AgentKind::Kimi => {
            let file = kimi_trust_file(homes, &key);
            make_private_dir(file.parent().expect("a trust file is in a folder"))
                .map_err(|e| format!("could not create {}: {e}", file.display()))?;
            // A file already there (the owner's own trust) is left as it is.
            let record = kimi_trust_record(&key);
            edit_config(
                &file,
                &|text| noting(if text.is_some() { Some(None) } else { Some(Some(record.clone())) }),
                before_rename,
            )
        }
        _ => return Ok(true),
    }?;
    if let (true, true, Some(ledger), Some(agent)) = (done, wrote.get(), ledger, ledger_agent(kind)) {
        let entry_folder = key.clone();
        let entry = Granted { agent: agent.to_string(), folder: key };
        let noted = read_ledger(ledger)
            .map_err(|e| format!("could not read {}: {e}", ledger.display()))
            .and_then(|mut granted| {
                if granted.contains(&entry) {
                    return Ok(());
                }
                granted.push(entry);
                write_ledger(ledger, &granted)
            });
        // Trust no sweep could find is not left behind: it is taken back
        // now, and the launch goes on untrusted (the agent asks, the run
        // parks).
        if let Err(e) = noted {
            let undone = untrust(homes, agent, &entry_folder);
            let error = undo_error(&e, undone);
            log::warn!("{}: {error}", worktree.display());
            return Err(error);
        }
    }
    Ok(done)
}

/// The ledger of the trust entries the app wrote itself, under `data_dir`.
pub(crate) fn pretrust_ledger(data_dir: &Path) -> PathBuf {
    data_dir.join("factory").join("pretrusted.json")
}

/// One entry of the ledger: `agent`'s config trusts `folder` because the
/// app wrote it so.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Granted {
    agent: String,
    folder: String,
}

fn ledger_agent(kind: &AgentKind) -> Option<&'static str> {
    match kind {
        AgentKind::ClaudeCode => Some("claude"),
        AgentKind::Codex => Some("codex"),
        AgentKind::Kimi => Some("kimi"),
        _ => None,
    }
}

/// The file in Kimi's trust store under `homes` that trusts `folder`.
fn kimi_trust_file(homes: &AgentHomes, folder: &str) -> PathBuf {
    homes
        .kimi
        .join("workspace-trust")
        .join(agent_runtime::kimi_trust_file_name(folder))
}

/// What Kimi writes in a trust file: the folder and when, in ms.
fn kimi_trust_record(folder: &str) -> String {
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    serde_json::json!({ "root": folder, "trustedAt": now_ms }).to_string()
}

/// Create `dir` (and its parents) if missing, readable by the owner only
/// on Unix, as Kimi creates its own.
fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// The ledger's entries; none when it is missing. One that will not parse
/// is moved aside to `pretrusted.json.corrupt` (so the grants it lists can
/// still be found) and a new one starts; any other read error is an error,
/// so the ledger is never overwritten unread.
fn read_ledger(ledger: &Path) -> io::Result<Vec<Granted>> {
    let bytes = match fs::read(ledger) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    match serde_json::from_slice(&bytes) {
        Ok(granted) => Ok(granted),
        Err(e) => {
            let aside = ledger.with_extension("json.corrupt");
            log::warn!("{} will not parse ({e}); moved to {}", ledger.display(), aside.display());
            fs::rename(ledger, &aside)?;
            Ok(Vec::new())
        }
    }
}

/// Write the ledger in one step, readable by the owner only.
fn write_ledger(ledger: &Path, granted: &[Granted]) -> Result<(), String> {
    let error = |e: io::Error| format!("could not write {}: {e}", ledger.display());
    let dir = ledger
        .parent()
        .ok_or_else(|| format!("{} has no folder", ledger.display()))?;
    fs::create_dir_all(dir).map_err(error)?;
    let json = serde_json::to_vec_pretty(granted).map_err(|e| e.to_string())?;
    // `NamedTempFile` is created 0600 on Unix.
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(error)?;
    tmp.write_all(&json).map_err(error)?;
    tmp.as_file().sync_all().map_err(error)?;
    tmp.persist(ledger).map_err(|e| error(e.error))?;
    Ok(())
}

/// Take back every pre-trust in the ledger under `data_dir` whose worktree
/// is gone, in the agents' configs where they live now. Logs what fails;
/// an entry that could not be taken back stays listed for the next sweep.
pub(crate) fn sweep(data_dir: &Path) {
    let Some(homes) = AgentHomes::from_env() else {
        return;
    };
    match revoke_where(&homes, &pretrust_ledger(data_dir), &|folder| !Path::new(folder).exists()) {
        Ok(0) => {}
        Ok(n) => log::info!("took back the pre-trust of {n} gone factory worktree(s)"),
        Err(e) => log::warn!("could not take back factory pre-trust: {e}"),
    }
}

/// Why trusting failed: the ledger could not record it (`e`), and whether
/// it was then taken back. An undo the config refused (it kept changing,
/// or would not parse: `Ok(false)`) did not take it back.
fn undo_error(e: &str, undone: Result<bool, String>) -> String {
    match undone {
        Ok(true) => format!("could not note the pre-trust, so it was taken back: {e}"),
        Ok(false) => format!(
            "could not note the pre-trust ({e}), and the config refused the undo, so the folder is still trusted"
        ),
        Err(undo) => format!(
            "could not note the pre-trust ({e}), nor take it back ({undo}): the folder is still trusted"
        ),
    }
}

/// Take back `agent`'s (`claude`, `codex`, `kimi`) trust in `folder` from its
/// config under `homes`, as [`edit_config`] answers; the caller holds
/// [`TRUST_WRITES`].
fn untrust(homes: &AgentHomes, agent: &str, folder: &str) -> Result<bool, String> {
    match agent {
        "claude" => edit_config(
            &homes.claude.join(".claude.json"),
            &|text| match text {
                None => Some(None),
                Some(text) => unset_json_true(text, &["projects", folder], "hasTrustDialogAccepted"),
            },
            &mut || {},
        ),
        "codex" => edit_config(
            &homes.codex.join("config.toml"),
            &|text| match text {
                None => Some(None),
                Some(text) => untrust_in_codex(text, folder),
            },
            &mut || {},
        ),
        // The file is named from the folder's path alone, so it is found
        // with the worktree gone.
        "kimi" => {
            let file = kimi_trust_file(homes, folder);
            match fs::remove_file(&file) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
                Err(e) => Err(format!("could not remove {}: {e}", file.display())),
            }
        }
        _ => Ok(true),
    }
}

/// Mark untrusted again every folder in `ledger` that `gone` says is gone,
/// and drop it from the ledger. An entry the owner changed since is left as
/// it is. How many were taken back.
fn revoke_where(
    homes: &AgentHomes,
    ledger: &Path,
    gone: &dyn Fn(&str) -> bool,
) -> Result<usize, String> {
    let _one_at_a_time = TRUST_WRITES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let granted = read_ledger(ledger).map_err(|e| format!("could not read {}: {e}", ledger.display()))?;
    let mut kept = Vec::new();
    let mut revoked = 0;
    for entry in &granted {
        if !gone(&entry.folder) {
            kept.push(entry.clone());
            continue;
        }
        let key = entry.folder.as_str();
        match untrust(homes, &entry.agent, key) {
            Ok(true) => revoked += 1,
            Ok(false) => kept.push(entry.clone()),
            Err(e) => {
                log::warn!("could not take back the pre-trust of {key}: {e}");
                kept.push(entry.clone());
            }
        }
    }
    if kept.len() != granted.len() {
        write_ledger(ledger, &kept)?;
    }
    Ok(revoked)
}

/// Serialises this app's own edits of the agents' config files.
static TRUST_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `path` resolved the way an agent sees its folder: canonical, without the
/// `\\?\` prefix `canonicalize` adds to a Windows path. `path` as given when
/// it does not resolve.
pub(crate) fn real_path(path: &Path) -> PathBuf {
    without_verbatim_prefix(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path,
    }
}

/// How many times an edit is tried when the file changes under it.
const TRIES: usize = 3;

/// Apply `change` to the text of `file` (`None` when it does not exist) and
/// write the result. `change` gives `None` to leave the file alone
/// (`Ok(false)`), `Some(None)` when nothing needs changing (`Ok(true)`).
/// When the file changed between the read and the rename, the edit starts
/// again from the new text; after [`TRIES`] it is left alone.
fn edit_config(
    file: &Path,
    change: &dyn Fn(Option<&str>) -> Option<Option<String>>,
    before_rename: &mut dyn FnMut(),
) -> Result<bool, String> {
    for _ in 0..TRIES {
        // Stamped before the read: a write in between shows as a change.
        let seen = stamp(file)?;
        let text = read_config(file)?;
        let new = match change(text.as_deref()) {
            None => return Ok(false),
            Some(None) => return Ok(true),
            Some(Some(new)) => new,
        };
        if replace_config(file, &new, (seen, text.as_deref()), before_rename)? {
            return Ok(true);
        }
        log::info!(
            "{} changed while it was edited; reading it again",
            file.display()
        );
    }
    log::warn!("{} kept changing; left alone", file.display());
    Ok(false)
}

/// `text` with `key` set to `true` at `path`: `None` when it does not parse
/// as objects all the way, `Some(None)` when it is already set. Every other
/// value keeps its exact text, so only the objects on `path` are encoded
/// again, with `text`'s own indent.
fn set_json_true(text: &str, path: &[&str], key: &str) -> Option<Option<String>> {
    let mut root = serde_json::from_str::<Object>(text).ok()?;
    if !root.set_true(path, key)? {
        return Some(None);
    }
    encode_like(&root, text).map(Some)
}

/// `text` with `key` at `path` turned from `true` to `false`, the way
/// [`set_json_true`] keeps the rest. `Some(None)` when it is not `true`
/// there (or the path is missing): nothing to take back.
fn unset_json_true(text: &str, path: &[&str], key: &str) -> Option<Option<String>> {
    let mut root = serde_json::from_str::<Object>(text).ok()?;
    if !root.unset_true(path, key) {
        return Some(None);
    }
    encode_like(&root, text).map(Some)
}

/// `root` encoded with `text`'s own indent and trailing whitespace.
fn encode_like(root: &Object, text: &str) -> Option<String> {
    let indent = text
        .lines()
        .nth(1)
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .filter(|indent| !indent.is_empty())
        .unwrap_or("  ");
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    root.serialize(&mut serializer).ok()?;
    let mut out = String::from_utf8(out).ok()?;
    out.push_str(&text[text.trim_end().len()..]);
    Some(out)
}

/// A JSON object kept as its members in order, each either untouched text or
/// an object on the edited path.
struct Object(Vec<(String, Member)>);

enum Member {
    Raw(Box<RawValue>),
    Object(Object),
}

impl Object {
    /// Set `key` to `true` at `path`. `None` when a member on `path` is not
    /// an object; `Some(false)` when it already was `true`.
    fn set_true(&mut self, path: &[&str], key: &str) -> Option<bool> {
        let Some((head, rest)) = path.split_first() else {
            let yes = || RawValue::from_string("true".into()).expect("valid JSON");
            return match self.0.iter_mut().find(|(k, _)| k == key) {
                Some((_, Member::Raw(raw))) if raw.get().trim() == "true" => Some(false),
                Some((_, member)) => {
                    *member = Member::Raw(yes());
                    Some(true)
                }
                None => {
                    self.0.push((key.to_string(), Member::Raw(yes())));
                    Some(true)
                }
            };
        };
        let at = match self.0.iter().position(|(k, _)| k == head) {
            Some(at) => at,
            None => {
                self.0
                    .push((head.to_string(), Member::Object(Object(Vec::new()))));
                self.0.len() - 1
            }
        };
        let member = &mut self.0[at].1;
        if let Member::Raw(raw) = member {
            *member = Member::Object(serde_json::from_str(raw.get()).ok()?);
        }
        match member {
            Member::Object(inner) => inner.set_true(rest, key),
            Member::Raw(_) => None,
        }
    }
}

impl Object {
    /// Set `key` at `path` to `false` when it is `true` there; `false` when
    /// it is not (or a member on `path` is missing or not an object).
    fn unset_true(&mut self, path: &[&str], key: &str) -> bool {
        let Some((head, rest)) = path.split_first() else {
            let Some((_, member)) = self.0.iter_mut().find(|(k, _)| k == key) else {
                return false;
            };
            if !matches!(member, Member::Raw(raw) if raw.get().trim() == "true") {
                return false;
            }
            *member = Member::Raw(RawValue::from_string("false".into()).expect("valid JSON"));
            return true;
        };
        let Some((_, member)) = self.0.iter_mut().find(|(k, _)| k == head) else {
            return false;
        };
        if let Member::Raw(raw) = member {
            match serde_json::from_str(raw.get()) {
                Ok(inner) => *member = Member::Object(inner),
                Err(_) => return false,
            }
        }
        match member {
            Member::Object(inner) => inner.unset_true(rest, key),
            Member::Raw(_) => false,
        }
    }
}

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Object;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object, A::Error> {
                let mut members = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    members.push((key, Member::Raw(value)));
                }
                Ok(Object(members))
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, _: A) -> Result<Object, A::Error> {
                Err(de::Error::custom("not an object"))
            }
        }
        deserializer.deserialize_map(Members)
    }
}

impl Serialize for Object {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, member) in &self.0 {
            match member {
                Member::Raw(raw) => map.serialize_entry(key, raw)?,
                Member::Object(object) => map.serialize_entry(key, object)?,
            }
        }
        map.end()
    }
}

/// Codex's `config.toml` `text` with `[projects."<key>"] trust_level =
/// "trusted"`, keeping the rest of its text. `None` when it does not parse,
/// `projects` or its entry is not a table, or the owner marked the folder
/// untrusted; `Some(None)` when it is already trusted.
fn trust_in_codex(text: &str, key: &str) -> Option<Option<String>> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    let projects = doc.entry("projects").or_insert_with(|| {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        toml_edit::Item::Table(table)
    });
    let projects = projects.as_table_mut()?;
    let entry = projects
        .entry(key)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    let entry = entry.as_table_like_mut()?;
    match entry.get("trust_level").and_then(|v| v.as_str()) {
        Some("trusted") => return Some(None),
        Some("untrusted") => return None,
        _ => {}
    }
    entry.insert("trust_level", toml_edit::value("trusted"));
    Some(Some(doc.to_string()))
}

/// Codex's `config.toml` `text` without the `trust_level = "trusted"` of
/// `[projects."<key>"]`, and without that table once nothing is left in it.
/// `None` when it does not parse; `Some(None)` when the folder is not
/// trusted there (the owner may have changed it since).
fn untrust_in_codex(text: &str, key: &str) -> Option<Option<String>> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    let Some(projects) = doc.get_mut("projects").and_then(|p| p.as_table_like_mut()) else {
        return Some(None);
    };
    let Some(entry) = projects.get_mut(key).and_then(|e| e.as_table_like_mut()) else {
        return Some(None);
    };
    if entry.get("trust_level").and_then(|v| v.as_str()) != Some("trusted") {
        return Some(None);
    }
    entry.remove("trust_level");
    if entry.is_empty() {
        projects.remove(key);
    }
    Some(Some(doc.to_string()))
}

/// What a change to a file shows: its size and modified time.
#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

/// `file`'s [`Stamp`], `None` when it does not exist.
fn stamp(file: &Path) -> Result<Option<Stamp>, String> {
    match fs::metadata(file) {
        Ok(meta) => Ok(Some(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read {}: {e}", file.display())),
    }
}

/// The text of `file`, `None` when it does not exist yet.
fn read_config(file: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read {}: {e}", file.display())),
    }
}

/// Replace `file`'s contents with `text` in one step: a temp file in the
/// same folder with the file's own permissions, renamed over it. A symlinked
/// config is written through to the file it points to. `Ok(false)`, and no
/// write, when the file no longer has the stamp or the text it was read
/// with (`read`): the bytes are compared too, as a rewrite of the same
/// length within one tick of the clock keeps the stamp.
fn replace_config(
    file: &Path,
    text: &str,
    read: (Option<Stamp>, Option<&str>),
    before_rename: &mut dyn FnMut(),
) -> Result<bool, String> {
    let error = |e: io::Error| format!("could not write {}: {e}", file.display());
    let target: PathBuf = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let dir = target
        .parent()
        .ok_or_else(|| format!("{} has no folder", target.display()))?;
    fs::create_dir_all(dir).map_err(error)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(error)?;
    tmp.write_all(text.as_bytes()).map_err(error)?;
    if let Ok(meta) = fs::metadata(&target) {
        fs::set_permissions(tmp.path(), meta.permissions()).map_err(error)?;
    }
    tmp.as_file().sync_all().map_err(error)?;
    before_rename();
    let (seen, seen_text) = read;
    if stamp(&target)? != seen || read_config(&target)?.as_deref() != seen_text {
        return Ok(false);
    }
    tmp.persist(&target).map_err(|e| error(e.error))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A worktree folder and the key the agents record it under.
    fn worktree() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let key = real_path(dir.path()).to_string_lossy().into_owned();
        (dir, key)
    }

    /// `~/.claude.json` as Claude Code writes it (two-space JSON, no final
    /// newline), with values a re-encode would change: a long float, an
    /// exponent, an integer too big for u64, a `\u` escape, non-ASCII text.
    const CLAUDE_JSON: &str = r#"{
  "numStartups": 12,
  "tipsHistory": {
    "a": 1
  },
  "lastCost": 0.12345678901234568,
  "tiny": 1e-7,
  "big": 100000000000000000000,
  "greeting": "caf\u00e9 – naïve",
  "projects": {
    "/elsewhere": {
      "allowedTools": [],
      "hasTrustDialogAccepted": false
    }
  },
  "empty": {}
}"#;

    const SETTINGS_JSON: &str = r#"{
  "model": "opus"
}
"#;

    const CODEX_TOML: &str = r#"# my settings
model = "gpt-5" # pinned

[projects."/elsewhere"]
trust_level = "trusted"

[tui]
notifications = true
"#;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn trust(kind: AgentKind, home: &Path, key: &str) -> Result<bool, String> {
        trust_worktree(&kind, &AgentHomes::under(home), Path::new(key), None)
    }

    /// `CLAUDE_JSON` with `key`'s entry added after the other project.
    fn claude_json_trusting(key: &str) -> String {
        let entry = serde_json::to_string(key).unwrap();
        CLAUDE_JSON.replace(
            "\n    }\n  },\n  \"empty\"",
            &format!(
                "\n    }},\n    {entry}: {{\n      \"hasTrustDialogAccepted\": true\n    }}\n  }},\n  \"empty\""
            ),
        )
    }

    #[test]
    fn trust_worktree_adds_only_its_keys() {
        assert!(
            CLAUDE_JSON.contains(r"caf\u00e9"),
            "the fixture keeps its escape"
        );
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let claude_json = home.path().join(".claude.json");
        let settings = home.path().join(".claude").join("settings.json");
        let codex = home.path().join(".codex").join("config.toml");
        write(&claude_json, CLAUDE_JSON);
        write(&settings, SETTINGS_JSON);
        write(&codex, CODEX_TOML);

        assert_eq!(trust(AgentKind::ClaudeCode, home.path(), &key), Ok(true));
        let expected = claude_json_trusting(&key);
        assert_ne!(expected, CLAUDE_JSON);
        assert_eq!(read(&claude_json), expected);
        // The owner's settings carry no consent of ours: the bypass warning
        // is accepted per launch, by flag.
        assert_eq!(read(&settings), SETTINGS_JSON);
        // Codex's config is not Claude Code's to touch.
        assert_eq!(read(&codex), CODEX_TOML);

        assert_eq!(trust(AgentKind::Codex, home.path(), &key), Ok(true));
        // The new table goes after the other project; nothing else moves.
        let table = format!(
            "[projects.{}]\ntrust_level = \"trusted\"\n\n",
            toml_edit::Key::new(key.as_str())
        );
        assert_eq!(
            read(&codex),
            CODEX_TOML.replace("[tui]", &format!("{table}[tui]"))
        );

        // Again: already in place, so nothing changes.
        let before = [read(&claude_json), read(&settings), read(&codex)];
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
            assert_eq!(trust(kind, home.path(), &key), Ok(true));
        }
        assert_eq!([read(&claude_json), read(&settings), read(&codex)], before);
    }

    /// What the app trusted is taken back once its worktree is gone, and
    /// only that: the owner's own entries, and folders still there, stay.
    #[test]
    fn pretrust_of_a_gone_worktree_is_taken_back() {
        let home = tempfile::tempdir().unwrap();
        let homes = AgentHomes::under(home.path());
        let ledger_dir = tempfile::tempdir().unwrap();
        let ledger = pretrust_ledger(ledger_dir.path());
        let claude_json = home.path().join(".claude.json");
        let codex = home.path().join(".codex").join("config.toml");
        write(&claude_json, CLAUDE_JSON);
        write(&codex, CODEX_TOML);
        let (gone_wt, gone) = worktree();
        let (_kept_wt, kept) = worktree();
        for key in [&gone, &kept] {
            for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
                assert_eq!(trust_worktree(&kind, &homes, Path::new(key), Some(&ledger)), Ok(true));
            }
        }
        // An entry already in place (the owner's own) is not the app's.
        assert_eq!(trust_worktree(&AgentKind::Codex, &homes, Path::new("/elsewhere"), Some(&ledger)), Ok(true));
        assert_eq!(read_ledger(&ledger).unwrap().len(), 4);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&ledger).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }

        drop(gone_wt);
        let gone_folder = |folder: &str| !Path::new(folder).exists();
        assert_eq!(revoke_where(&homes, &ledger, &gone_folder), Ok(2));
        // Claude Code: the gone folder's trust is off, the kept one's on.
        let claude: serde_json::Value = serde_json::from_str(&read(&claude_json)).unwrap();
        assert_eq!(claude["projects"][&gone]["hasTrustDialogAccepted"], false);
        assert_eq!(claude["projects"][&kept]["hasTrustDialogAccepted"], true);
        assert_eq!(claude["projects"]["/elsewhere"]["hasTrustDialogAccepted"], false);
        // Codex: the gone folder's table is gone; the rest is as it was.
        let toml = read(&codex);
        let doc = toml.parse::<toml_edit::DocumentMut>().unwrap();
        let level = |key: &str| doc["projects"].get(key).map(|e| e["trust_level"].as_str().map(str::to_string));
        assert_eq!(level(&gone), None, "{toml}");
        assert_eq!(level(&kept), Some(Some("trusted".to_string())), "{toml}");
        assert_eq!(level("/elsewhere"), Some(Some("trusted".to_string())), "{toml}");
        assert_eq!(read_ledger(&ledger).unwrap().len(), 2);
        // Again: nothing left to take back.
        assert_eq!(revoke_where(&homes, &ledger, &gone_folder), Ok(0));

        // An entry the owner changed since is left as it is, and dropped.
        let mut text = read(&codex);
        text = text.replace(
            &format!("[projects.{}]\ntrust_level = \"trusted\"", toml_edit::Key::new(kept.as_str())),
            &format!("[projects.{}]\ntrust_level = \"untrusted\"", toml_edit::Key::new(kept.as_str())),
        );
        write(&codex, &text);
        assert_eq!(revoke_where(&homes, &ledger, &|_| true), Ok(2));
        assert!(read(&codex).contains("\"untrusted\""));
        assert!(read_ledger(&ledger).unwrap().is_empty());
    }

    /// A ledger that won't parse is kept aside, not overwritten: the grants
    /// it lists can still be found and taken back by hand.
    #[test]
    fn a_corrupt_ledger_is_kept_aside() {
        let home = tempfile::tempdir().unwrap();
        let homes = AgentHomes::under(home.path());
        let ledger_dir = tempfile::tempdir().unwrap();
        let ledger = pretrust_ledger(ledger_dir.path());
        write(&ledger, "{not json");
        let (_wt, key) = worktree();
        assert_eq!(trust_worktree(&AgentKind::Codex, &homes, Path::new(&key), Some(&ledger)), Ok(true));
        assert_eq!(read(&ledger.with_extension("json.corrupt")), "{not json");
        assert_eq!(read_ledger(&ledger).unwrap().len(), 1);
    }

    /// Trust the ledger can't record is taken back at once: nothing is left
    /// trusted that a sweep could not find.
    #[test]
    fn trust_the_ledger_cannot_record_is_undone() {
        let home = tempfile::tempdir().unwrap();
        let homes = AgentHomes::under(home.path());
        let claude_json = home.path().join(".claude.json");
        let codex = home.path().join(".codex").join("config.toml");
        write(&claude_json, CLAUDE_JSON);
        write(&codex, CODEX_TOML);
        let ledger_dir = tempfile::tempdir().unwrap();
        let ledger = pretrust_ledger(ledger_dir.path());
        // A folder where the ledger should be: it can be neither read nor written.
        fs::create_dir_all(&ledger).unwrap();
        let (_wt, key) = worktree();
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
            let refused = trust_worktree(&kind, &homes, Path::new(&key), Some(&ledger));
            assert!(refused.is_err(), "{kind}: {refused:?}");
        }
        let claude: serde_json::Value = serde_json::from_str(&read(&claude_json)).unwrap();
        assert_ne!(claude["projects"][&key]["hasTrustDialogAccepted"], true);
        let doc = read(&codex).parse::<toml_edit::DocumentMut>().unwrap();
        assert!(doc["projects"].get(&key).is_none(), "{doc}");
        assert!(ledger.is_dir(), "the ledger's place is left alone");
    }

    #[test]
    fn a_refused_undo_is_not_reported_as_done() {
        assert_eq!(
            undo_error("disk full", Ok(true)),
            "could not note the pre-trust, so it was taken back: disk full"
        );
        let refused = undo_error("disk full", Ok(false));
        assert!(refused.contains("is still trusted"), "{refused}");
        assert!(!refused.contains("taken back:"), "{refused}");
        let failed = undo_error("disk full", Err("read-only".into()));
        assert!(failed.contains("read-only") && failed.contains("is still trusted"), "{failed}");
    }

    #[test]
    fn an_existing_entry_gains_only_the_trust_key() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let entry = serde_json::to_string(&key).unwrap();
        let claude_json = home.path().join(".claude.json");
        let before = format!(
            "{{\n  \"projects\": {{\n    {entry}: {{\n      \"lastCost\": 0.30000000000000004,\n      \"hasTrustDialogAccepted\": false\n    }}\n  }}\n}}"
        );
        write(&claude_json, &before);
        assert_eq!(trust(AgentKind::ClaudeCode, home.path(), &key), Ok(true));
        assert_eq!(
            read(&claude_json),
            before.replace(
                "\"hasTrustDialogAccepted\": false",
                "\"hasTrustDialogAccepted\": true"
            )
        );

        let codex = home.path().join(".codex").join("config.toml");
        let toml_key = toml_edit::Key::new(key.as_str()).to_string();
        let before = format!("[projects.{toml_key}]\nmodel = \"o3\" # mine\n");
        write(&codex, &before);
        assert_eq!(trust(AgentKind::Codex, home.path(), &key), Ok(true));
        assert_eq!(read(&codex), format!("{before}trust_level = \"trusted\"\n"));
    }

    #[test]
    fn a_folder_the_owner_marked_untrusted_stays_untrusted() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let codex = home.path().join(".codex").join("config.toml");
        let toml_key = toml_edit::Key::new(key.as_str()).to_string();
        let before = format!("[projects.{toml_key}]\ntrust_level = \"untrusted\" # mine\n");
        write(&codex, &before);
        assert_eq!(trust(AgentKind::Codex, home.path(), &key), Ok(false));
        assert_eq!(read(&codex), before);
    }

    #[test]
    fn missing_configs_are_created_with_only_these_keys() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
            assert_eq!(trust(kind, home.path(), &key), Ok(true));
        }
        let entry = serde_json::to_string(&key).unwrap();
        assert_eq!(
            read(&home.path().join(".claude.json")),
            format!(
                "{{\n  \"projects\": {{\n    {entry}: {{\n      \"hasTrustDialogAccepted\": true\n    }}\n  }}\n}}"
            )
        );
        assert!(!home.path().join(".claude").exists(), "no settings.json");
        let doc: toml_edit::DocumentMut = read(&home.path().join(".codex").join("config.toml"))
            .parse()
            .unwrap();
        assert_eq!(
            doc["projects"][key.as_str()]["trust_level"].as_str(),
            Some("trusted")
        );
    }

    #[test]
    fn the_agents_own_config_folders_are_honoured() {
        let vars = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        use os_compat::Os;
        let on = |os, set| AgentHomes::from_vars(crate::platform::home_vars(os), &vars(set));
        let homes = |set| on(Os::Mac, set);
        assert_eq!(
            homes(&[("HOME", "/h")]),
            Some(AgentHomes::under(Path::new("/h")))
        );
        // Both set: Windows takes its profile folder, the Mac its HOME.
        let both: &'static [(&'static str, &'static str)] =
            &[("HOME", "/h"), ("USERPROFILE", "/p")];
        assert_eq!(
            on(Os::Windows, both),
            Some(AgentHomes::under(Path::new("/p")))
        );
        assert_eq!(on(Os::Mac, both), Some(AgentHomes::under(Path::new("/h"))));
        assert_eq!(
            on(Os::Linux, both),
            Some(AgentHomes::under(Path::new("/h")))
        );
        assert_eq!(
            on(Os::Windows, &[("HOME", "/h")]),
            Some(AgentHomes::under(Path::new("/h")))
        );
        // No HOME: the Windows profile folder.
        assert_eq!(
            homes(&[("USERPROFILE", "/p")]),
            Some(AgentHomes::under(Path::new("/p")))
        );
        assert_eq!(
            homes(&[
                ("HOME", "/h"),
                ("CLAUDE_CONFIG_DIR", "/c"),
                ("CODEX_HOME", "/x"),
                ("KIMI_CODE_HOME", "/k")
            ]),
            Some(AgentHomes {
                claude: "/c".into(),
                codex: "/x".into(),
                kimi: "/k".into()
            })
        );
        assert_eq!(AgentHomes::under(Path::new("/h")).kimi, Path::new("/h/.kimi-code"));
        // An empty override is no override.
        assert_eq!(
            homes(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", " ")]),
            Some(AgentHomes::under(Path::new("/h")))
        );
        assert_eq!(homes(&[("CLAUDE_CONFIG_DIR", "/c")]), None);
        assert_eq!(homes(&[]), None);

        // And the edit goes to that folder.
        let dirs = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let homes = AgentHomes {
            claude: dirs.path().join("claude"),
            codex: dirs.path().join("codex"),
            kimi: dirs.path().join("kimi"),
        };
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Kimi] {
            assert_eq!(trust_worktree(&kind, &homes, Path::new(&key), None), Ok(true));
        }
        assert!(dirs.path().join("claude").join(".claude.json").exists());
        assert!(dirs.path().join("codex").join("config.toml").exists());
        assert!(dirs.path().join("kimi").join("workspace-trust").is_dir());
    }

    /// Kimi's trust file for `key` under `home`.
    fn kimi_file(home: &Path, key: &str) -> PathBuf {
        home.join(".kimi-code")
            .join("workspace-trust")
            .join(agent_runtime::kimi_trust_file_name(key))
    }

    // Kimi trusts a folder by a file in its store, named for the folder:
    // the app writes one in Kimi's form when there is none.
    #[test]
    fn kimi_is_pre_trusted_by_a_file_in_its_store() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        assert_eq!(trust(AgentKind::Kimi, home.path(), &key), Ok(true));
        let file = kimi_file(home.path(), &key);
        let record: serde_json::Value = serde_json::from_str(&read(&file)).unwrap();
        assert_eq!(record["root"], key.as_str());
        assert!(record["trustedAt"].as_u64().unwrap() > 1_700_000_000_000, "{record}");
        assert_eq!(record.as_object().unwrap().len(), 2, "{record}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(mode(&file) & 0o077, 0, "{:o}", mode(&file));
            assert_eq!(mode(file.parent().unwrap()) & 0o077, 0);
        }
        // Again: already in place, so nothing changes.
        let before = read(&file);
        assert_eq!(trust(AgentKind::Kimi, home.path(), &key), Ok(true));
        assert_eq!(read(&file), before);
        // Nothing else of Kimi's is touched.
        assert_eq!(fs::read_dir(home.path().join(".kimi-code")).unwrap().count(), 1);
    }

    /// The app's Kimi trust is listed and taken back once its worktree is
    /// gone; a file the owner already had is neither.
    #[test]
    fn kimi_pretrust_of_a_gone_worktree_is_taken_back() {
        let home = tempfile::tempdir().unwrap();
        let homes = AgentHomes::under(home.path());
        let ledger_dir = tempfile::tempdir().unwrap();
        let ledger = pretrust_ledger(ledger_dir.path());
        let (gone_wt, gone) = worktree();
        let (_kept_wt, kept) = worktree();
        let (owners_wt, owners) = worktree();
        let owners_file = kimi_file(home.path(), &owners);
        let mine = format!("{{\"root\":{},\"trustedAt\":1}}", serde_json::to_string(&owners).unwrap());
        write(&owners_file, &mine);
        for key in [&gone, &kept, &owners] {
            assert_eq!(trust_worktree(&AgentKind::Kimi, &homes, Path::new(key), Some(&ledger)), Ok(true));
        }
        assert_eq!(read(&owners_file), mine, "the owner's file is left as it is");
        assert_eq!(
            read_ledger(&ledger).unwrap(),
            [
                Granted { agent: "kimi".into(), folder: gone.clone() },
                Granted { agent: "kimi".into(), folder: kept.clone() },
            ]
        );

        drop(gone_wt);
        drop(owners_wt);
        let gone_folder = |folder: &str| !Path::new(folder).exists();
        assert_eq!(revoke_where(&homes, &ledger, &gone_folder), Ok(1));
        assert!(!kimi_file(home.path(), &gone).exists());
        assert!(kimi_file(home.path(), &kept).exists());
        assert_eq!(read(&owners_file), mine, "the owner's file is kept");
        assert_eq!(read_ledger(&ledger).unwrap(), [Granted { agent: "kimi".into(), folder: kept.clone() }]);
        // A file already gone is taken back all the same.
        fs::remove_file(kimi_file(home.path(), &kept)).unwrap();
        assert_eq!(revoke_where(&homes, &ledger, &|_| true), Ok(1));
        assert!(read_ledger(&ledger).unwrap().is_empty());
    }

    // Review Focus 3: a config the app cannot read safely is never written.
    #[test]
    fn a_config_that_wont_parse_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let claude_json = home.path().join(".claude.json");
        let codex = home.path().join(".codex").join("config.toml");
        for broken in [
            "{\n  \"projects\": {\n",
            "[1, 2]",
            "{\n  \"projects\": [\"/a\"]\n}",
            "{\n  \"projects\": {\n    \"KEY\": 3\n  }\n}",
        ] {
            let broken = broken.replace("KEY", &key);
            write(&claude_json, &broken);
            assert_eq!(
                trust(AgentKind::ClaudeCode, home.path(), &key),
                Ok(false),
                "{broken}"
            );
            assert_eq!(read(&claude_json), broken);
        }
        for broken in [
            "model = \n",
            "projects = \"no\"\n",
            "projects = { a = 1 }\n",
            "[projects]\nKEY = 3\n",
        ] {
            let broken = broken.replace("KEY", &toml_edit::Key::new(key.as_str()).to_string());
            write(&codex, &broken);
            assert_eq!(
                trust(AgentKind::Codex, home.path(), &key),
                Ok(false),
                "{broken}"
            );
            assert_eq!(read(&codex), broken);
        }
        // No stray temp files are left beside them.
        let names = |dir: &Path| {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&home.path().join(".codex")), ["config.toml"]);
        assert_eq!(names(home.path()), [".claude.json", ".codex"]);
    }

    // R5: a write a running Claude makes while ours is in flight survives.
    // A rewrite of the same length that keeps the modified time is still
    // seen: the bytes are compared too.
    #[test]
    fn a_same_length_rewrite_in_one_tick_is_read_again() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let claude_json = home.path().join(".claude.json");
        write(&claude_json, CLAUDE_JSON);
        let theirs = CLAUDE_JSON.replace("\"numStartups\": 12", "\"numStartups\": 99");
        assert_eq!(theirs.len(), CLAUDE_JSON.len());
        let mut calls = 0;
        let mut claude_writes = || {
            calls += 1;
            if calls == 1 {
                let modified = fs::metadata(&claude_json).unwrap().modified().unwrap();
                fs::write(&claude_json, &theirs).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&claude_json)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
                assert_eq!(
                    fs::metadata(&claude_json).unwrap().modified().unwrap(),
                    modified
                );
            }
        };
        assert_eq!(
            trust_worktree_with(
                &AgentKind::ClaudeCode,
                &AgentHomes::under(home.path()),
                Path::new(&key),
                None,
                &mut claude_writes,
            ),
            Ok(true)
        );
        assert_eq!(calls, 2, "the edit ran again on Claude's text");
        let expected =
            claude_json_trusting(&key).replace("\"numStartups\": 12", "\"numStartups\": 99");
        assert_eq!(read(&claude_json), expected);
    }

    #[test]
    fn a_config_changed_before_the_rename_is_read_again() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let claude_json = home.path().join(".claude.json");
        write(&claude_json, CLAUDE_JSON);
        let theirs = CLAUDE_JSON.replace("\"numStartups\": 12", "\"numStartups\": 13000");
        let mut calls = 0;
        let mut claude_writes = || {
            calls += 1;
            if calls == 1 {
                fs::write(&claude_json, &theirs).unwrap();
            }
        };
        assert_eq!(
            trust_worktree_with(
                &AgentKind::ClaudeCode,
                &AgentHomes::under(home.path()),
                Path::new(&key),
                None,
                &mut claude_writes,
            ),
            Ok(true)
        );
        assert_eq!(calls, 2, "the edit ran again on Claude's text");
        // Both writes are in the file.
        let expected =
            claude_json_trusting(&key).replace("\"numStartups\": 12", "\"numStartups\": 13000");
        assert_eq!(read(&claude_json), expected);
    }

    #[test]
    fn a_config_that_keeps_changing_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        for (kind, file, start) in [
            (
                AgentKind::ClaudeCode,
                home.path().join(".claude.json"),
                "{}",
            ),
            (
                AgentKind::Codex,
                home.path().join(".codex").join("config.toml"),
                "",
            ),
        ] {
            write(&file, start);
            let mut calls = 0;
            let mut keeps_writing = || {
                calls += 1;
                let text = match kind {
                    AgentKind::Codex => format!("n = {}\n", "1".repeat(calls)),
                    _ => format!("{{\n  \"n\": {}\n}}", "1".repeat(calls)),
                };
                fs::write(&file, text).unwrap();
            };
            assert_eq!(
                trust_worktree_with(
                    &kind,
                    &AgentHomes::under(home.path()),
                    Path::new(&key),
                    None,
                    &mut keeps_writing,
                ),
                Ok(false),
                "{kind}"
            );
            assert_eq!(calls, TRIES);
            // Its last write stands; ours never landed.
            assert!(!read(&file).contains(&key[1..]), "{}", read(&file));
            assert!(read(&file).contains(&"1".repeat(TRIES)));
        }
    }

    #[test]
    fn agents_without_a_trust_prompt_write_nothing() {
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        for kind in [
            AgentKind::Pi,
            AgentKind::OpenCode,
            AgentKind::Other("x".into()),
        ] {
            assert_eq!(trust(kind, home.path(), &key), Ok(true));
        }
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn concurrent_stages_keep_each_other_s_entries() {
        let home = tempfile::tempdir().unwrap();
        let worktrees: Vec<_> = (0..8).map(|_| worktree()).collect();
        std::thread::scope(|scope| {
            for (_, key) in &worktrees {
                for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
                    let home = home.path();
                    scope.spawn(move || {
                        assert_eq!(trust(kind, home, key), Ok(true));
                    });
                }
            }
        });
        let claude: serde_json::Value =
            serde_json::from_str(&read(&home.path().join(".claude.json"))).unwrap();
        let codex: toml_edit::DocumentMut = read(&home.path().join(".codex").join("config.toml"))
            .parse()
            .unwrap();
        for (_, key) in &worktrees {
            assert_eq!(
                claude["projects"][key]["hasTrustDialogAccepted"], true,
                "{key}"
            );
            assert_eq!(
                codex["projects"][key.as_str()]["trust_level"].as_str(),
                Some("trusted")
            );
        }
    }

    #[test]
    fn a_windows_verbatim_prefix_is_dropped() {
        // A folder that does not resolve stays as given.
        assert_eq!(
            real_path(Path::new("/no/such/folder")),
            PathBuf::from("/no/such/folder")
        );
        let drop = |s: &str| without_verbatim_prefix(PathBuf::from(s));
        assert_eq!(drop(r"\\?\C:\work\t1"), PathBuf::from(r"C:\work\t1"));
        // A network share keeps it: `\\srv\share` is not the same string.
        assert_eq!(
            drop(r"\\?\UNC\srv\share"),
            PathBuf::from(r"\\?\UNC\srv\share")
        );
        assert_eq!(drop("/Users/me/t1"), PathBuf::from("/Users/me/t1"));
    }

    #[cfg(unix)]
    #[test]
    fn a_rewrite_keeps_the_file_mode_and_its_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let (_wt, key) = worktree();
        let real = home.path().join("dotfiles").join("claude.json");
        write(&real, CLAUDE_JSON);
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = home.path().join(".claude.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(trust(AgentKind::ClaudeCode, home.path(), &key), Ok(true));
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(read(&real).contains("\"hasTrustDialogAccepted\": true"));
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
