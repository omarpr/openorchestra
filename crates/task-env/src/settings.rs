//! Per-project environment settings, `<data_dir>/environments/settings.json`.
//!
//! Kept out of the hooks TOML, whose bytes the approval fingerprint hashes
//! (toggling would ask for approval again), and out of `prefs.json`, which an
//! older build rewrites from its own struct (it would drop the key).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::env_root;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSettings {
    /// Projects whose environment starts with each new or restored task.
    #[serde(default)]
    pub start_with_task: Vec<String>,
}

impl EnvSettings {
    pub fn path(data_dir: &Path) -> PathBuf {
        env_root(data_dir).join("settings.json")
    }

    /// The settings; defaults when the file is missing or unreadable.
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read(Self::path(data_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        crate::write_atomic(&Self::path(data_dir), &json)
    }

    /// Set project `repo`'s switch in the settings on disk, under the
    /// environments lock, and return them: another instance's switches are
    /// kept as it last saved them.
    pub fn set_saved(data_dir: &Path, repo: &str, on: bool) -> io::Result<Self> {
        let _lock = crate::lock(data_dir)?;
        let mut fresh = Self::load(data_dir);
        fresh.set_start_with_task(repo, on);
        fresh.save(data_dir)?;
        Ok(fresh)
    }

    /// Whether project `repo`'s switch is on.
    pub fn start_with_task(&self, repo: &str) -> bool {
        self.start_with_task.iter().any(|r| r == repo)
    }

    pub fn set_start_with_task(&mut self, repo: &str, on: bool) {
        self.start_with_task.retain(|r| r != repo);
        if on {
            self.start_with_task.push(repo.to_string());
            self.start_with_task.sort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_by_default_and_survives_a_save() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = EnvSettings::load(tmp.path());
        assert!(!s.start_with_task("web"));
        s.set_start_with_task("web", true);
        s.set_start_with_task("web", true);
        s.save(tmp.path()).unwrap();
        let mut back = EnvSettings::load(tmp.path());
        assert!(back.start_with_task("web"));
        assert_eq!(back.start_with_task, vec!["web"]);
        back.set_start_with_task("web", false);
        back.save(tmp.path()).unwrap();
        assert!(!EnvSettings::load(tmp.path()).start_with_task("web"));
    }

    #[test]
    fn a_switch_set_in_one_instance_is_not_undone_by_another() {
        let tmp = tempfile::tempdir().unwrap();
        // Both instances loaded "web" on.
        EnvSettings::set_saved(tmp.path(), "web", true).unwrap();
        let release = EnvSettings::load(tmp.path());
        assert!(release.start_with_task("web"));
        // Dev turns it off; release then turns on an unrelated project.
        EnvSettings::set_saved(tmp.path(), "web", false).unwrap();
        let after = EnvSettings::set_saved(tmp.path(), "api", true).unwrap();
        assert!(!after.start_with_task("web"), "the old value is not saved again");
        assert!(after.start_with_task("api"));
        assert_eq!(EnvSettings::load(tmp.path()), after);
    }

    #[test]
    fn a_broken_file_is_the_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        std::fs::write(EnvSettings::path(tmp.path()), "nope").unwrap();
        assert_eq!(EnvSettings::load(tmp.path()), EnvSettings::default());
    }
}
