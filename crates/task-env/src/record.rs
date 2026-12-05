//! The environment record and its store,
//! `<data_dir>/environments/environments.json`.
//!
//! A record opens at Start and closes only when a stop succeeds or the
//! script reported `gone=1`, so an environment nobody is looking at is
//! never forgotten. The Dev and release apps share `<data_dir>`, so a save
//! merges with the copy on disk first, as `PanesState::merge_from` does.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::env_root;
use crate::report::Report;

/// How a closed record closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// A stop succeeded (or there was no stop copy to run).
    Stopped,
    /// The start script exited after reporting `gone=1`.
    Ended,
}

/// One environment: a member repo of a task, across its starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvRecord {
    /// `HARNESS_ENV_NAME`; also the key and the folder's name.
    pub name: String,
    pub task_id: String,
    pub task_slug: String,
    pub task_name: String,
    pub repo: String,
    /// The member worktree start ran in.
    pub worktree: PathBuf,
    /// The pane and tab holding the Start tab (its tmux session is
    /// `session_name(pane_key, tab_id)`).
    pub pane_key: String,
    pub tab_id: u64,
    pub port: u16,
    /// Epoch seconds of the first Start of this record.
    pub opened_at: u64,
    pub open: bool,
    /// For a closed record, how it closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// A stop script was copied at the last Start.
    pub has_stop_copy: bool,
    /// The last report read, so a gone task's entry still has its id and link.
    #[serde(default)]
    pub last_report: Report,
    /// The last stop's error and output tail, while it is left running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop_error: Option<String>,
    /// The values the last Start gave the scripts (`HARNESS_*`), so Stop
    /// runs with the same ones after the task is gone.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// When this record last changed (epoch milliseconds), for merging.
    #[serde(default)]
    pub updated: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OnDisk {
    #[serde(default)]
    records: Vec<EnvRecord>,
    /// Environment name → its reserved port.
    #[serde(default)]
    ports: BTreeMap<String, u16>,
}

/// Every environment record and port reservation.
#[derive(Debug)]
pub struct EnvStore {
    path: PathBuf,
    pub records: Vec<EnvRecord>,
    pub ports: BTreeMap<String, u16>,
    /// Names this instance removed since it loaded: a merge must not bring
    /// them back from the copy on disk.
    removed: BTreeSet<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl EnvStore {
    pub fn path(data_dir: &Path) -> PathBuf {
        env_root(data_dir).join("environments.json")
    }

    /// The store at `data_dir`; empty when the file is missing or unreadable.
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path(data_dir);
        let disk = read(&path);
        EnvStore {
            path,
            records: disk.records,
            ports: disk.ports,
            removed: BTreeSet::new(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&EnvRecord> {
        self.records.iter().find(|r| r.name == name)
    }

    /// `task_id`'s record for `repo`, open or closed.
    pub fn find(&self, task_id: &str, repo: &str) -> Option<&EnvRecord> {
        self.records
            .iter()
            .find(|r| r.task_id == task_id && r.repo == repo)
    }

    /// `task_id`'s open records.
    pub fn open_for_task<'a>(&'a self, task_id: &'a str) -> impl Iterator<Item = &'a EnvRecord> + 'a {
        self.records.iter().filter(move |r| r.open && r.task_id == task_id)
    }

    /// Every name in use, for [`crate::env_name`]'s `taken`.
    pub fn names(&self) -> Vec<String> {
        self.records.iter().map(|r| r.name.clone()).collect()
    }

    /// Add `rec`, or replace the record of its name, stamping it now.
    pub fn upsert(&mut self, mut rec: EnvRecord) {
        rec.updated = now_ms().max(self.get(&rec.name).map_or(0, |r| r.updated + 1));
        self.removed.remove(&rec.name);
        match self.records.iter_mut().find(|r| r.name == rec.name) {
            Some(slot) => *slot = rec,
            None => self.records.push(rec),
        }
    }

    /// Forget `name`: its record and its port.
    pub fn remove(&mut self, name: &str) {
        self.records.retain(|r| r.name != name);
        self.ports.remove(name);
        self.removed.insert(name.to_string());
    }

    /// Take in what another instance saved: per name the newer record wins
    /// (ours on a tie); names only on disk are kept unless we removed them.
    fn merge_from(&mut self, disk: OnDisk) {
        for theirs in disk.records {
            if self.removed.contains(&theirs.name) {
                continue;
            }
            match self.records.iter_mut().find(|r| r.name == theirs.name) {
                Some(ours) if theirs.updated > ours.updated => *ours = theirs,
                Some(_) => {}
                None => self.records.push(theirs),
            }
        }
        for (name, port) in disk.ports {
            if !self.removed.contains(&name) {
                self.ports.entry(name).or_insert(port);
            }
        }
    }

    /// Re-read the file and merge it in (another instance's changes).
    pub fn reload(&mut self) {
        let disk = read(&self.path);
        self.merge_from(disk);
    }

    /// Merge with the copy on disk, then write the result whole.
    pub fn save(&mut self) -> io::Result<()> {
        self.reload();
        let disk = OnDisk {
            records: self.records.clone(),
            ports: self.ports.clone(),
        };
        let json = serde_json::to_vec_pretty(&disk).map_err(io::Error::other)?;
        crate::write_atomic(&self.path, &json)
    }
}

fn read(path: &Path) -> OnDisk {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn sample(name: &str, task_id: &str, repo: &str) -> EnvRecord {
    EnvRecord {
        name: name.into(),
        task_id: task_id.into(),
        task_slug: "slug".into(),
        task_name: "Task".into(),
        repo: repo.into(),
        worktree: PathBuf::from("/wt"),
        pane_key: "task:t:member:w".into(),
        tab_id: 7,
        port: 41000,
        opened_at: 1,
        open: true,
        outcome: None,
        has_stop_copy: false,
        last_report: Report::default(),
        last_stop_error: None,
        env: vec![("HARNESS_ENV_NAME".into(), name.into())],
        updated: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_store_loads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        store.upsert(sample("oo-a-web", "t1", "web"));
        store.ports.insert("oo-a-web".into(), 41000);
        store.save().unwrap();
        let back = EnvStore::load(tmp.path());
        assert_eq!(back.records.len(), 1);
        assert_eq!(back.get("oo-a-web").unwrap().repo, "web");
        assert_eq!(back.get("oo-a-web").unwrap().env, sample("oo-a-web", "t1", "web").env);
        assert_eq!(back.ports.get("oo-a-web"), Some(&41000));
        assert_eq!(back.find("t1", "web").unwrap().name, "oo-a-web");
        assert_eq!(back.open_for_task("t1").count(), 1);
        // Written whole: no temp file left beside it.
        let names: Vec<_> = std::fs::read_dir(env_root(tmp.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["environments.json"]);
    }

    #[test]
    fn a_save_keeps_what_another_instance_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let mut dev = EnvStore::load(tmp.path());
        let mut release = EnvStore::load(tmp.path());
        dev.upsert(sample("a", "t1", "web"));
        dev.save().unwrap();
        release.upsert(sample("b", "t2", "api"));
        release.ports.insert("b".into(), 41001);
        release.save().unwrap();
        let back = EnvStore::load(tmp.path());
        assert!(back.get("a").is_some() && back.get("b").is_some());
        assert_eq!(back.ports.get("b"), Some(&41001));
    }

    #[test]
    fn the_newer_record_wins_a_merge_and_a_removed_one_stays_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut one = EnvStore::load(tmp.path());
        one.upsert(sample("a", "t1", "web"));
        one.upsert(sample("gone", "t1", "api"));
        one.save().unwrap();
        let mut two = EnvStore::load(tmp.path());
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut closed = sample("a", "t1", "web");
        closed.open = false;
        two.upsert(closed);
        two.save().unwrap();
        // `one` still holds the older open copy; saving keeps the newer.
        one.remove("gone");
        one.save().unwrap();
        let back = EnvStore::load(tmp.path());
        assert!(!back.get("a").unwrap().open, "the newer close wins");
        assert!(back.get("gone").is_none(), "a removed record is not merged back");
    }

    #[test]
    fn a_missing_or_broken_file_is_an_empty_store() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(EnvStore::load(tmp.path()).records.is_empty());
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        std::fs::write(EnvStore::path(tmp.path()), "{ not json").unwrap();
        assert!(EnvStore::load(tmp.path()).records.is_empty());
    }
}
