//! The environment record and its store,
//! `<data_dir>/environments/environments.json`.
//!
//! A record opens at Start and closes only when a stop succeeds or the
//! script reported `gone=1`, so an environment nobody is looking at is
//! never forgotten. The Dev and release apps share `<data_dir>`, so every
//! change is a transaction ([`EnvStore::update`]): under the environments
//! lock it re-reads the file, applies the change to that copy and writes it
//! back. An instance never writes its own older copy over another's.

use std::collections::BTreeMap;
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
    /// Start tab sessions of earlier launches that a Start or Redeploy has
    /// replaced but not yet confirmed ended. Saved with the new `tab_id`,
    /// so an app that quits mid-Redeploy still knows to end them: Stop ends
    /// them with the current one, and the next Start does too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retiring: Vec<String>,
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
    /// When this record last changed (epoch milliseconds).
    #[serde(default)]
    pub updated: u64,
}

/// A task being archived or removed, by the instance with `pid`: no Start
/// of its environments is published until it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ending {
    pub pid: u32,
    /// Which run of that process wrote it ([`instance`]): a mark left by an
    /// app that died is not taken for this one's when the pid is reused.
    /// Absent (0) in marks older builds wrote.
    #[serde(default)]
    pub instance: u64,
}

impl Ending {
    /// A mark by this instance.
    fn mine() -> Self {
        Ending {
            pid: std::process::id(),
            instance: instance(),
        }
    }

    /// Whether this instance wrote it.
    pub fn is_mine(&self) -> bool {
        self.pid == std::process::id() && self.instance == instance()
    }

    /// Whether the instance that wrote it still runs: this one, or another
    /// process that is alive. A mark with this process's pid from an
    /// earlier run of it is not.
    fn live(&self) -> bool {
        if self.pid == std::process::id() {
            self.instance == instance()
        } else {
            crate::pid_alive(self.pid)
        }
    }
}

/// This process's run: a number drawn once per process, never 0.
fn instance() -> u64 {
    static INSTANCE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *INSTANCE.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        (nanos ^ (u64::from(std::process::id()) << 32)).max(1)
    })
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OnDisk {
    #[serde(default)]
    records: Vec<EnvRecord>,
    /// Environment name → its reserved port.
    #[serde(default)]
    ports: BTreeMap<String, u16>,
    /// Task id → the instances archiving or removing it.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "ending_marks"
    )]
    ending: BTreeMap<String, Vec<Ending>>,
}

/// The ending marks as written: a list per task, or one mark as builds
/// before took them.
fn ending_marks<'de, D>(d: D) -> Result<BTreeMap<String, Vec<Ending>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Marks {
        Many(Vec<Ending>),
        One(Ending),
    }
    let marks = BTreeMap::<String, Marks>::deserialize(d)?;
    Ok(marks
        .into_iter()
        .map(|(task, m)| match m {
            Marks::Many(v) => (task, v),
            Marks::One(e) => (task, vec![e]),
        })
        .collect())
}

/// Every environment record and port reservation.
#[derive(Debug)]
pub struct EnvStore {
    path: PathBuf,
    pub records: Vec<EnvRecord>,
    pub ports: BTreeMap<String, u16>,
    /// Tasks being archived or removed ([`Self::is_ending`]): a mark per
    /// instance ending each, so one end's finish never clears another's.
    pub ending: BTreeMap<String, Vec<Ending>>,
    /// Why the file could not be read at the last load or reload: the
    /// records shown are then none, and every change fails until it can.
    pub error: Option<String>,
    data_dir: PathBuf,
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

    /// The store at `data_dir`; empty when the file is missing or
    /// unreadable (then [`Self::error`] says why).
    pub fn load(data_dir: &Path) -> Self {
        let mut store = Self::empty(data_dir);
        store.reload();
        store
    }

    /// The store at `data_dir` as it is on disk now; an error when the file
    /// is there but unreadable. For decisions that must not take an
    /// unreadable store for an empty one.
    pub fn load_strict(data_dir: &Path) -> io::Result<Self> {
        let mut store = Self::empty(data_dir);
        let disk = read_strict(&store.path)?;
        store.set(disk);
        Ok(store)
    }

    fn empty(data_dir: &Path) -> Self {
        EnvStore {
            path: Self::path(data_dir),
            records: Vec::new(),
            ports: BTreeMap::new(),
            ending: BTreeMap::new(),
            error: None,
            data_dir: data_dir.to_path_buf(),
        }
    }

    fn set(&mut self, disk: OnDisk) {
        self.records = disk.records;
        self.ports = disk.ports;
        self.ending = disk.ending;
        self.error = None;
    }

    /// Whether `task_id` is being archived or removed by a live instance.
    pub fn is_ending(&self, task_id: &str) -> bool {
        self.ending
            .get(task_id)
            .is_some_and(|marks| marks.iter().any(Ending::live))
    }

    /// Mark `task_id` as being archived or removed by this instance, beside
    /// any other instance's mark. Inside [`Self::update`] only.
    pub fn mark_ending(&mut self, task_id: &str) {
        let marks = self.ending.entry(task_id.to_string()).or_default();
        if !marks.iter().any(Ending::is_mine) {
            marks.push(Ending::mine());
        }
    }

    /// This instance's end of `task_id` is over: its mark goes, and only
    /// its own. Inside [`Self::update`] only.
    pub fn clear_ending(&mut self, task_id: &str) {
        if let Some(marks) = self.ending.get_mut(task_id) {
            marks.retain(|e| !e.is_mine());
            if marks.is_empty() {
                self.ending.remove(task_id);
            }
        }
    }

    /// `name`'s record, to change inside [`Self::update`].
    pub fn get_mut(&mut self, name: &str) -> Option<&mut EnvRecord> {
        self.records.iter_mut().find(|r| r.name == name)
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
    /// Inside [`Self::update`] only.
    pub fn upsert(&mut self, mut rec: EnvRecord) {
        rec.updated = now_ms().max(self.get(&rec.name).map_or(0, |r| r.updated + 1));
        match self.records.iter_mut().find(|r| r.name == rec.name) {
            Some(slot) => *slot = rec,
            None => self.records.push(rec),
        }
    }

    /// Forget `name`: its record and its port. Inside [`Self::update`] only.
    pub fn remove(&mut self, name: &str) {
        self.records.retain(|r| r.name != name);
        self.ports.remove(name);
    }

    /// Re-read the file: what this and other instances last saved. An
    /// unreadable file leaves no records and sets [`Self::error`].
    pub fn reload(&mut self) {
        match read_strict(&self.path) {
            Ok(disk) => self.set(disk),
            Err(e) => {
                self.set(OnDisk::default());
                self.error = Some(e.to_string());
            }
        }
    }

    /// One change, as a transaction: under the environments lock, re-read
    /// the file, apply `change` to that copy and write it back whole. Only
    /// once the write succeeded does this store become the result; on an
    /// error it is the file's copy and the change is not made.
    ///
    /// A file that is there but cannot be read or parsed (a newer build's
    /// records, a broken write) is an error, not an empty store: writing over
    /// it would lose every open record in it.
    pub fn update<T>(&mut self, change: impl FnOnce(&mut EnvStore) -> T) -> io::Result<T> {
        let _lock = crate::lock(&self.data_dir)?;
        let disk = match read_strict(&self.path) {
            Ok(disk) => disk,
            Err(e) => {
                self.reload();
                return Err(e);
            }
        };
        let mut fresh = Self::empty(&self.data_dir);
        fresh.set(disk);
        let out = change(&mut fresh);
        // Ending marks of instances that are gone (quit mid-archive) go.
        for marks in fresh.ending.values_mut() {
            marks.retain(Ending::live);
        }
        fresh.ending.retain(|_, marks| !marks.is_empty());
        let disk = OnDisk {
            records: fresh.records.clone(),
            ports: fresh.ports.clone(),
            ending: fresh.ending.clone(),
        };
        let written = serde_json::to_vec_pretty(&disk)
            .map_err(io::Error::other)
            .and_then(|json| crate::write_atomic(&self.path, &json));
        match written {
            Ok(()) => {
                *self = fresh;
                Ok(out)
            }
            Err(e) => {
                self.reload();
                Err(e)
            }
        }
    }
}

/// The file's contents: empty when it is missing, an error when it is there
/// but unreadable or not a store. A record whose name is not a valid
/// environment name (a damaged file) makes it unreadable: its name would be
/// a path.
fn read_strict(path: &Path) -> io::Result<OnDisk> {
    let invalid = |what: String| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not readable: {what}", path.display()),
        )
    };
    match std::fs::read(path) {
        Ok(bytes) => {
            let disk: OnDisk = serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
            if let Some(bad) = disk.records.iter().find(|r| !crate::valid_name(&r.name)) {
                return Err(invalid(format!("{:?} is not an environment name", bad.name)));
            }
            Ok(disk)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(OnDisk::default()),
        Err(e) => Err(e),
    }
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
        retiring: Vec::new(),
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
        store
            .update(|s| {
                s.upsert(sample("oo-a-web", "t1", "web"));
                s.ports.insert("oo-a-web".into(), 41000);
            })
            .unwrap();
        let back = EnvStore::load(tmp.path());
        assert_eq!(back.records.len(), 1);
        assert_eq!(back.get("oo-a-web").unwrap().repo, "web");
        assert_eq!(back.get("oo-a-web").unwrap().env, sample("oo-a-web", "t1", "web").env);
        assert_eq!(back.ports.get("oo-a-web"), Some(&41000));
        assert_eq!(back.find("t1", "web").unwrap().name, "oo-a-web");
        assert_eq!(back.open_for_task("t1").count(), 1);
        assert_eq!(store.records, back.records, "the store is what was written");
        // Written whole: no temp file left beside it (the lock file stays).
        let mut names: Vec<_> = std::fs::read_dir(env_root(tmp.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, vec![".lock", "environments.json"]);
    }

    #[test]
    fn two_instances_from_the_same_snapshot_keep_both_records_and_ports() {
        let tmp = tempfile::tempdir().unwrap();
        let mut dev = EnvStore::load(tmp.path());
        let mut release = EnvStore::load(tmp.path());
        // Both reserve from what they loaded: the second sees the first's.
        let reserve = |s: &mut EnvStore, name: &str, task: &str| {
            let port = crate::reserve(&mut s.ports, name, |_| true).unwrap();
            let mut rec = sample(name, task, "web");
            rec.port = port;
            s.upsert(rec);
            port
        };
        let a = dev.update(|s| reserve(s, "a", "t1")).unwrap();
        let b = release.update(|s| reserve(s, "b", "t2")).unwrap();
        assert_ne!(a, b, "one port is never handed out twice");
        let back = EnvStore::load(tmp.path());
        assert!(back.get("a").is_some() && back.get("b").is_some());
        assert_eq!(back.ports.get("a"), Some(&a));
        assert_eq!(back.ports.get("b"), Some(&b));
    }

    #[test]
    fn a_removed_record_is_not_written_back_by_a_stale_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let mut one = EnvStore::load(tmp.path());
        one.update(|s| {
            s.upsert(sample("gone", "t1", "api"));
            s.ports.insert("gone".into(), 41000);
        })
        .unwrap();
        // Both loaded the open record.
        let mut two = EnvStore::load(tmp.path());
        one.update(|s| s.remove("gone")).unwrap();
        // `two` still holds it; an unrelated change does not bring it back.
        assert!(two.get("gone").is_some());
        two.update(|s| s.upsert(sample("other", "t2", "web"))).unwrap();
        let back = EnvStore::load(tmp.path());
        assert!(back.get("gone").is_none(), "a removed record stays removed");
        assert!(!back.ports.contains_key("gone"));
        assert!(back.get("other").is_some());
        assert!(two.get("gone").is_none(), "and the stale copy is gone");
    }

    #[test]
    fn a_change_applies_to_the_latest_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let mut one = EnvStore::load(tmp.path());
        one.update(|s| s.upsert(sample("a", "t1", "web"))).unwrap();
        let mut two = EnvStore::load(tmp.path());
        two.update(|s| s.get_mut("a").unwrap().open = false).unwrap();
        // `one` never saw the close; its change to another field keeps it.
        one.update(|s| {
            if let Some(r) = s.get_mut("a") {
                r.last_stop_error = Some("x".into());
            }
        })
        .unwrap();
        let back = EnvStore::load(tmp.path());
        let a = back.get("a").unwrap();
        assert!(!a.open, "the other instance's close holds");
        assert_eq!(a.last_stop_error.as_deref(), Some("x"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_write_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        store.update(|s| s.upsert(sample("a", "t1", "web"))).unwrap();
        let root = env_root(tmp.path());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = store.update(|s| s.upsert(sample("b", "t2", "api")));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert!(store.get("b").is_none(), "the change is rolled back");
        assert!(store.get("a").is_some());
        assert!(EnvStore::load(tmp.path()).get("b").is_none());
    }

    #[test]
    fn a_change_never_writes_over_a_file_it_cannot_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        // A newer build's record, say: not one this build can parse.
        let broken = r#"{"records":[{"name":"a","from_the_future":true}]}"#;
        std::fs::write(EnvStore::path(tmp.path()), broken).unwrap();
        let mut store = EnvStore::load(tmp.path());
        let err = store.update(|s| s.upsert(sample("b", "t", "web"))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(EnvStore::path(tmp.path())).unwrap(), broken);
        assert!(store.get("b").is_none());
    }

    #[test]
    fn a_missing_or_broken_file_is_an_empty_store() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(EnvStore::load(tmp.path()).records.is_empty());
        assert!(EnvStore::load(tmp.path()).error.is_none());
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        std::fs::write(EnvStore::path(tmp.path()), "{ not json").unwrap();
        let broken = EnvStore::load(tmp.path());
        assert!(broken.records.is_empty());
        assert!(broken.error.is_some(), "and says it could not read it");
        assert!(EnvStore::load_strict(tmp.path()).is_err());
    }

    #[test]
    fn a_record_named_like_a_path_makes_the_store_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        store.update(|s| s.upsert(sample("oo-a-web", "t1", "web"))).unwrap();
        let text = std::fs::read_to_string(EnvStore::path(tmp.path())).unwrap();
        std::fs::write(EnvStore::path(tmp.path()), text.replace("oo-a-web", "../neighbor")).unwrap();
        assert!(EnvStore::load_strict(tmp.path()).is_err());
        assert!(store.update(|_| ()).is_err());
        assert!(store.records.is_empty() && store.error.is_some());
    }

    #[test]
    fn an_ending_mark_holds_only_while_its_instance_lives() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        store.update(|s| s.mark_ending("t1")).unwrap();
        let other = EnvStore::load(tmp.path());
        assert!(other.is_ending("t1"), "another instance sees it");
        assert!(!other.is_ending("t2"));
        // An instance that quit mid-archive: its mark is ignored, then goes.
        store
            .update(|s| {
                s.ending.insert("t2".into(), vec![Ending { pid: u32::MAX - 1, instance: 7 }]);
            })
            .unwrap();
        assert!(!store.is_ending("t2"));
        // Only this run's own mark is its own to clear.
        assert!(Ending::mine().is_mine());
        assert!(!Ending { pid: std::process::id(), instance: 0 }.is_mine());
        assert!(!Ending { pid: u32::MAX - 1, instance: instance() }.is_mine());
        // One that died, its pid now this process's: not taken for ours.
        for instance in [0, instance().wrapping_add(1)] {
            let stale = Ending { pid: std::process::id(), instance };
            store.update(|s| s.ending.insert("t3".into(), vec![stale])).unwrap();
            assert!(!store.is_ending("t3"), "instance {instance}");
            assert!(!EnvStore::load(tmp.path()).ending.contains_key("t3"), "and it goes");
        }
        store.update(|s| s.ending.remove("t1")).unwrap();
        assert!(EnvStore::load(tmp.path()).ending.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn one_end_of_a_task_never_clears_another_instances() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = EnvStore::load(tmp.path());
        // Another live instance (this test's parent process) ends it too.
        let other = Ending { pid: std::os::unix::process::parent_id(), instance: 7 };
        store.update(|s| s.ending.insert("t".into(), vec![other])).unwrap();
        store.update(|s| s.mark_ending("t")).unwrap();
        store.update(|s| s.mark_ending("t")).unwrap();
        assert_eq!(EnvStore::load(tmp.path()).ending["t"].len(), 2, "one mark each");
        // This end is over: the other's still holds Start off.
        store.update(|s| s.clear_ending("t")).unwrap();
        let after = EnvStore::load(tmp.path());
        assert!(after.is_ending("t"));
        assert_eq!(after.ending["t"], vec![other]);
        // Its own clear leaves the task free.
        store.update(|s| s.ending.get_mut("t").unwrap().clear()).unwrap();
        assert!(EnvStore::load(tmp.path()).ending.is_empty());
    }

    #[test]
    fn an_ending_mark_older_builds_wrote_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(EnvStore::path(tmp.path()).parent().unwrap()).unwrap();
        let pid = std::process::id();
        let json = format!(r#"{{"records":[],"ports":{{}},"ending":{{"t":{{"pid":{pid}}}}}}}"#);
        std::fs::write(EnvStore::path(tmp.path()), json).unwrap();
        let store = EnvStore::load_strict(tmp.path()).unwrap();
        assert_eq!(store.ending["t"], vec![Ending { pid, instance: 0 }]);
    }
}
