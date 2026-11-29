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
}

impl AgentHomes {
    /// The agents' default folders under `home`.
    pub(crate) fn under(home: &Path) -> Self {
        AgentHomes {
            claude: home.to_path_buf(),
            codex: home.join(".codex"),
        }
    }

    /// The folders the agents themselves use: `$CLAUDE_CONFIG_DIR` and
    /// `$CODEX_HOME` when set, else the defaults under the home folder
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
            codex: set("CODEX_HOME").or_else(|| defaults.map(|d| d.codex))?,
        })
    }
}

/// Record `worktree` as trusted in `kind`'s own config under `homes`.
/// `Ok(false)` when it was left alone: the config would not parse, kept
/// changing under the edit, or (Codex) marks the folder untrusted. `Ok(true)`
/// when the entry is in place (or `kind` has nothing to record). `Err` when a
/// config could not be read or written.
pub(crate) fn trust_worktree(
    kind: &AgentKind,
    homes: &AgentHomes,
    worktree: &Path,
) -> Result<bool, String> {
    trust_worktree_with(kind, homes, worktree, &mut || {})
}

/// [`trust_worktree`], calling `before_rename` between writing the temp file
/// and checking the config is unchanged (a seam for tests).
fn trust_worktree_with(
    kind: &AgentKind,
    homes: &AgentHomes,
    worktree: &Path,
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
    match kind {
        AgentKind::ClaudeCode => edit_config(
            &homes.claude.join(".claude.json"),
            &|text| {
                set_json_true(
                    text.unwrap_or("{}"),
                    &["projects", &key],
                    "hasTrustDialogAccepted",
                )
            },
            before_rename,
        ),
        AgentKind::Codex => edit_config(
            &homes.codex.join("config.toml"),
            &|text| trust_in_codex(text.unwrap_or(""), &key),
            before_rename,
        ),
        _ => Ok(true),
    }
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
    Some(Some(out))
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
        let key = fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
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
        trust_worktree(&kind, &AgentHomes::under(home), Path::new(key))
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
                ("CODEX_HOME", "/x")
            ]),
            Some(AgentHomes {
                claude: "/c".into(),
                codex: "/x".into()
            })
        );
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
        };
        for kind in [AgentKind::ClaudeCode, AgentKind::Codex] {
            assert_eq!(trust_worktree(&kind, &homes, Path::new(&key)), Ok(true));
        }
        assert!(dirs.path().join("claude").join(".claude.json").exists());
        assert!(dirs.path().join("codex").join("config.toml").exists());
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
