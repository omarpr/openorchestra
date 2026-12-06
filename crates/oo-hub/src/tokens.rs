//! Per-agent tokens: who a caller is, persisted so agents that outlive an app
//! restart keep their identity.
//!
//! The file holds every live token, so it is readable by this user only
//! (`0600` in a `0700` folder on Unix). On Windows it sits in the user's
//! profile, which is private by default.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "tokens.json";

/// Who holds a token: an agent tab in one task member.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Identity {
    pub task_id: String,
    pub worktree_id: String,
    pub tab_id: String,
    pub role: Role,
}

/// An agent the user opened, or a helper another agent spawned.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Role {
    Agent,
    /// Spawned by `of_tab` in task `of_task`; helpers can't spawn.
    Helper {
        of_tab: String,
        of_task: String,
    },
}

impl Identity {
    pub fn is_helper(&self) -> bool {
        matches!(self.role, Role::Helper { .. })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenFile {
    tokens: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    token: String,
    identity: Identity,
}

/// Every live token, mirrored to `<dir>/tokens.json` on each change.
#[derive(Debug)]
pub struct TokenStore {
    dir: PathBuf,
    entries: Vec<Entry>,
}

impl TokenStore {
    /// Read `<dir>/tokens.json` (an absent file is an empty store) and make
    /// sure the folder and file are private. A file that doesn't parse is
    /// treated as empty: those agents lose their identity, nothing more.
    pub fn load(dir: &Path) -> io::Result<Self> {
        os_compat::private_fs::create_private_dirs(dir)?;
        restrict_dir(dir)?;
        let path = dir.join(FILE_NAME);
        let entries = match fs::read_to_string(&path) {
            Ok(text) => {
                restrict_file(&path);
                match serde_json::from_str::<TokenFile>(&text) {
                    Ok(f) => f.tokens,
                    Err(e) => {
                        eprintln!("[oo-hub] {}: {e}; starting with no tokens", path.display());
                        Vec::new()
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(TokenStore {
            dir: dir.to_path_buf(),
            entries,
        })
    }

    /// A new random token for `id`, written to disk before it is returned.
    /// Older tokens of the same tab stop working (a relaunch replaces them).
    pub fn mint(&mut self, id: Identity) -> io::Result<String> {
        let token = new_token();
        let before = self.entries.clone();
        self.entries.retain(|e| e.identity.tab_id != id.tab_id);
        self.entries.push(Entry {
            token: token.clone(),
            identity: id,
        });
        if let Err(e) = self.save() {
            self.entries = before;
            return Err(e);
        }
        Ok(token)
    }

    /// Keep only tokens of these tabs (the app calls it after a restart with
    /// the tabs that are still alive).
    pub fn retain_tabs(&mut self, live: &[String]) {
        self.revoke_where(|id| !live.iter().any(|t| t == &id.tab_id));
    }

    /// Some token for this tab is live.
    pub fn has_tab(&self, tab_id: &str) -> bool {
        self.entries.iter().any(|e| e.identity.tab_id == tab_id)
    }

    /// Forget every token of an agent tab (the tab closed).
    pub fn revoke_tab(&mut self, tab_id: &str) {
        self.revoke_where(|id| id.tab_id == tab_id);
    }

    /// Forget every token of a task (archived or deleted).
    pub fn revoke_task(&mut self, task_id: &str) {
        self.revoke_where(|id| id.task_id == task_id);
    }

    /// The identity a token stands for. Every stored token is compared in
    /// constant time, so timing reveals neither which token nor how much of
    /// one was right.
    pub fn resolve(&self, token: &str) -> Option<&Identity> {
        if token.is_empty() {
            return None;
        }
        let mut found = None;
        for e in &self.entries {
            if constant_time_eq(e.token.as_bytes(), token.as_bytes()) && found.is_none() {
                found = Some(&e.identity);
            }
        }
        found
    }

    fn revoke_where(&mut self, f: impl Fn(&Identity) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|e| !f(&e.identity));
        if self.entries.len() != before {
            if let Err(e) = self.save() {
                // Still revoked in memory; a reload could bring it back.
                eprintln!("[oo-hub] saving revoked tokens: {e}");
            }
        }
    }

    /// Temp file then rename, so a reader never sees a half-written file.
    fn save(&self) -> io::Result<()> {
        os_compat::private_fs::create_private_dirs(&self.dir)?;
        restrict_dir(&self.dir)?;
        let body = serde_json::to_vec_pretty(&TokenFile {
            tokens: self.entries.clone(),
        })
        .map_err(io::Error::other)?;
        write_private(&self.dir.join(FILE_NAME), &body)
    }
}

/// 32 random bytes, hex: two v4 UUIDs' random bits.
fn new_token() -> String {
    format!(
        "oo_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Write `body` to `path` readable by this user only, atomically.
pub(crate) fn write_private(path: &Path, body: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let _ = fs::remove_file(&tmp);
    {
        let mut f = private_file(&tmp)?;
        f.write_all(body)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

#[cfg(unix)]
fn private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
pub(crate) fn restrict_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(crate) fn restrict_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Re-tighten a file an older build may have left with default permissions.
#[cfg(unix)]
fn restrict_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(task: &str, tab: &str) -> Identity {
        Identity {
            task_id: task.into(),
            worktree_id: "wt".into(),
            tab_id: tab.into(),
            role: Role::Agent,
        }
    }

    #[test]
    fn tokens_are_distinct_and_long() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = TokenStore::load(dir.path()).unwrap();
        let a = s.mint(id("t", "a")).unwrap();
        let b = s.mint(id("t", "b")).unwrap();
        assert_ne!(a, b);
        assert_eq!(a.len(), 3 + 64);
        assert_eq!(s.resolve(&a), Some(&id("t", "a")));
        assert_eq!(s.resolve(&b), Some(&id("t", "b")));
        assert_eq!(s.resolve(&a[..a.len() - 1]), None);
        assert_eq!(s.resolve(""), None);
    }

    #[test]
    fn corrupt_file_is_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE_NAME), b"{not json").unwrap();
        let s = TokenStore::load(dir.path()).unwrap();
        assert!(s.entries.is_empty());
    }

    #[test]
    fn helper_role_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let helper = Identity {
            role: Role::Helper {
                of_tab: "x".into(),
                of_task: "y".into(),
            },
            ..id("t", "h")
        };
        let tok = TokenStore::load(dir.path())
            .unwrap()
            .mint(helper.clone())
            .unwrap();
        let s = TokenStore::load(dir.path()).unwrap();
        assert_eq!(s.resolve(&tok), Some(&helper));
        assert!(s.resolve(&tok).unwrap().is_helper());
    }
}
