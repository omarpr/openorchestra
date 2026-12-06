//! Per-agent tokens: who a caller is, persisted so agents that outlive an app
//! restart keep their identity.
//!
//! The file holds every live token, so it is readable by this user only
//! (`0600` in a `0700` folder on Unix). On Windows it sits in the user's
//! profile, which is private by default.

use sha2::{Digest, Sha256};
use std::fs;
use std::io;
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
    digest: String,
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
        let mut migrated = false;
        let entries = match fs::read_to_string(&path) {
            Ok(text) => {
                #[cfg(windows)]
                os_compat::fs::restrict_to_user(&path)?;
                #[cfg(unix)]
                restrict_file(&path);
                #[derive(Deserialize)]
                struct OnDisk {
                    tokens: Vec<StoredEntry>,
                }
                #[derive(Deserialize)]
                struct StoredEntry {
                    token: Option<String>,
                    digest: Option<String>,
                    identity: Identity,
                }
                match serde_json::from_str::<OnDisk>(&text) {
                    Ok(f) => f
                        .tokens
                        .into_iter()
                        .filter_map(|e| {
                            let digest = match e.token {
                                Some(token) => {
                                    migrated = true;
                                    token_digest(&token)
                                }
                                None => e.digest.filter(|d| {
                                    d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())
                                })?,
                            };
                            Some(Entry {
                                digest,
                                identity: e.identity,
                            })
                        })
                        .collect(),
                    Err(e) => {
                        eprintln!("[oo-hub] {}: {e}; starting with no tokens", path.display());
                        Vec::new()
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let store = TokenStore {
            dir: dir.to_path_buf(),
            entries,
        };
        if migrated {
            store.save()?;
        }
        store.remove_orphaned_files();
        Ok(store)
    }

    /// Remove the per-tab credential files ([`Self::mint_file`]) of tokens
    /// no longer listed: an app that quit or crashed before it removed
    /// them. A live token's file stays: a launch under a login shell the
    /// app can't quote for reads it for as long as the tab lives.
    fn remove_orphaned_files(&self) {
        let Ok(files) = fs::read_dir(self.dir.join("tab-tokens")) else {
            return;
        };
        for file in files.flatten() {
            let name = file.file_name();
            if !name.to_str().is_some_and(|digest| self.has_digest(digest)) {
                let _ = fs::remove_file(file.path());
            }
        }
    }

    /// A new random token for `id`, written to disk before it is returned.
    /// Older tokens of the same tab stop working (a relaunch replaces them).
    pub fn mint(&mut self, id: Identity) -> io::Result<String> {
        let token = new_token();
        let before = self.entries.clone();
        self.entries.retain(|e| e.identity.tab_id != id.tab_id);
        self.entries.push(Entry {
            digest: token_digest(&token),
            identity: id,
        });
        if let Err(e) = self.save() {
            self.entries = before;
            return Err(e);
        }
        for old in before.iter().filter(|old| !self.has_digest(&old.digest)) {
            self.remove_file(&old.digest);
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
        let digest = token_digest(token);
        let mut found = None;
        for e in &self.entries {
            if constant_time_eq(e.digest.as_bytes(), digest.as_bytes()) && found.is_none() {
                found = Some(&e.identity);
            }
        }
        found
    }

    pub fn mint_file(&mut self, id: Identity) -> io::Result<PathBuf> {
        let tab = id.tab_id.clone();
        let token = self.mint(id)?;
        let path = self.dir.join("tab-tokens").join(token_digest(&token));
        if let Err(e) = write_private(&path, token.as_bytes()) {
            self.revoke_tab(&tab);
            return Err(e);
        }
        Ok(path)
    }

    fn has_digest(&self, digest: &str) -> bool {
        self.entries.iter().any(|e| e.digest == digest)
    }

    fn remove_file(&self, digest: &str) {
        let _ = fs::remove_file(self.dir.join("tab-tokens").join(digest));
    }

    fn revoke_where(&mut self, f: impl Fn(&Identity) -> bool) {
        let before = self.entries.len();
        for e in self.entries.iter().filter(|e| f(&e.identity)) {
            self.remove_file(&e.digest);
        }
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
    os_compat::private_fs::write_private(path, body)?;
    #[cfg(windows)]
    os_compat::fs::restrict_to_user(path)?;
    Ok(())
}

fn token_digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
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
    fn old_tokens_are_migrated_on_load_and_new_tokens_only_store_digests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let legacy =
            serde_json::json!({"tokens":[{"token":"old-example","identity":id("t","old")}]});
        fs::write(&path, legacy.to_string()).unwrap();
        let mut store = TokenStore::load(dir.path()).unwrap();
        assert_eq!(store.resolve("old-example"), Some(&id("t", "old")));
        assert!(!fs::read_to_string(&path).unwrap().contains("old-example"));
        let new = store.mint(id("t", "new")).unwrap();
        assert!(!fs::read_to_string(path).unwrap().contains(&new));
        assert_eq!(
            TokenStore::load(dir.path()).unwrap().resolve(&new),
            Some(&id("t", "new"))
        );
    }

    #[test]
    fn a_tab_s_credential_file_goes_with_its_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = TokenStore::load(dir.path()).unwrap();
        let kept = s.mint_file(id("t", "a")).unwrap();
        let closed = s.mint_file(id("t", "b")).unwrap();
        let relaunched = s.mint_file(id("t", "c")).unwrap();
        s.revoke_tab("b");
        assert!(!closed.exists(), "a closed tab's file");
        let again = s.mint_file(id("t", "c")).unwrap();
        assert!(!relaunched.exists(), "a relaunched tab's old file");
        // A file left by a token no longer listed (an app that quit before
        // removing it) goes at the next load; a live token's stays.
        let orphan = dir.path().join("tab-tokens").join("0".repeat(64));
        fs::write(&orphan, "x").unwrap();
        drop(s);
        let _s = TokenStore::load(dir.path()).unwrap();
        assert!(!orphan.exists(), "an orphaned file");
        assert!(kept.exists() && again.exists());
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
