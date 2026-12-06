//! Ready-made start and stop script pairs the scripts editor offers as a
//! starting point (task environments, milestone 3).
//!
//! Each pair is two real shell files under `ready_made/`, so `bash -n` and
//! `shellcheck` can check them. Writing one replaces the project's start and
//! stop scripts and lists exactly them in its hooks file. Approval follows
//! content: when that changes the scripts or lists, the approval print
//! changes and the next Start asks again; writing the identical pair over
//! an approved copy keeps its approval.

use std::fs;
use std::path::Path;

use os_compat::private_fs;

use crate::hooks::{
    canonical_rel, hook_script_path, load_file, local_hooks_path, script_template,
    write_hooks_toml, HookScriptPhase, HooksError,
};

/// A start and stop script pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptPair {
    /// Stable key, for the editor's element ids.
    pub key: &'static str,
    /// Its short name, as the editor shows it ("Use sbx scripts").
    pub label: &'static str,
    /// Where it runs the environment, for the editor's tooltip.
    pub runs_on: &'static str,
    pub start: &'static str,
    pub stop: &'static str,
}

impl ScriptPair {
    /// The pair's script for `phase` (start or stop).
    pub fn script(&self, phase: HookScriptPhase) -> Option<&'static str> {
        match phase {
            HookScriptPhase::Start => Some(self.start),
            HookScriptPhase::Stop => Some(self.stop),
            HookScriptPhase::Setup | HookScriptPhase::Teardown => None,
        }
    }
}

/// Runs the environment on Docker Sandboxes (`sbx`), in Docker's cloud or a
/// local VM.
pub const SBX: ScriptPair = ScriptPair {
    key: "sbx",
    label: "sbx",
    runs_on: "Docker Sandboxes",
    start: include_str!("ready_made/sbx-start.sh"),
    stop: include_str!("ready_made/sbx-stop.sh"),
};

/// Every pair the editor offers, in order.
pub const READY_MADE: &[ScriptPair] = &[SBX];

const PAIR_PHASES: [HookScriptPhase; 2] = [HookScriptPhase::Start, HookScriptPhase::Stop];

/// What a phase's script is now, compared with what writing `pair` puts there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Current {
    /// Missing, or byte for byte the editor's template or the pair's own.
    Untouched,
    /// The user's own edits.
    Edited,
}

fn current(
    data_dir: &Path,
    repo: &str,
    phase: HookScriptPhase,
    pair: &ScriptPair,
) -> Result<Current, HooksError> {
    match fs::read(hook_script_path(phase, data_dir, repo)) {
        Ok(bytes) => {
            let untouched = bytes == script_template(phase).as_bytes()
                || pair.script(phase).is_some_and(|s| bytes == s.as_bytes());
            Ok(if untouched {
                Current::Untouched
            } else {
                Current::Edited
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Current::Untouched),
        Err(e) => Err(e.into()),
    }
}

/// Whether writing `pair` must ask first: a start or stop script has the
/// user's own edits, or a phase lists a script other than the canonical one
/// (which would no longer run). Opening a phase in the editor writes its
/// template at once, so a script equal to it counts as untouched.
pub fn pair_needs_confirm(
    data_dir: &Path,
    repo: &str,
    pair: &ScriptPair,
) -> Result<bool, HooksError> {
    let listed = load_file(&local_hooks_path(data_dir, repo))?.unwrap_or_default();
    for phase in PAIR_PHASES {
        let list = match phase {
            HookScriptPhase::Start => &listed.start.scripts,
            _ => &listed.stop.scripts,
        };
        if list.iter().any(|s| s != &canonical_rel(phase)) {
            return Ok(true);
        }
        if current(data_dir, repo, phase, pair)? == Current::Edited {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a start or stop phase lists scripts besides the canonical one.
pub fn pair_drops_listed_scripts(data_dir: &Path, repo: &str) -> Result<bool, HooksError> {
    let listed = load_file(&local_hooks_path(data_dir, repo))?.unwrap_or_default();
    Ok(PAIR_PHASES.into_iter().any(|phase| {
        let list = match phase {
            HookScriptPhase::Start => &listed.start.scripts,
            _ => &listed.stop.scripts,
        };
        list.iter().any(|s| s != &canonical_rel(phase))
    }))
}

/// Write `pair` as the project's start and stop scripts. Only ever writes
/// under `data_dir`.
///
/// A script with the user's own edits is first copied beside it as
/// `start.sh.prev` / `stop.sh.prev` (replacing an older copy); those are not
/// listed, so they never run. Both scripts get mode 700, and the hooks file's
/// start and stop lists become exactly the canonical scripts. Setup and
/// teardown are left as they are.
///
/// Both new scripts are written beside their targets, and the edited ones
/// copied to `.prev`, before either target is replaced: a failure there
/// leaves the current pair and hooks file as they were, never a new start
/// with an old stop. What is left after that is two renames in one folder.
pub fn write_script_pair(data_dir: &Path, repo: &str, pair: &ScriptPair) -> Result<(), HooksError> {
    let mut staged: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let prepared = (|| -> Result<(), HooksError> {
        for phase in PAIR_PHASES {
            let path = hook_script_path(phase, data_dir, repo);
            if let Some(parent) = path.parent() {
                private_fs::create_private_dirs(parent)?;
            }
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(".tmp");
            let tmp = std::path::PathBuf::from(tmp);
            staged.push((tmp.clone(), path.clone()));
            // Made new with its final mode (a stale file or link there is
            // removed, never written through), runnable by this user only.
            private_fs::write_new_file(
                &tmp,
                pair.script(phase).unwrap_or_default().as_bytes(),
                0o700,
            )?;
        }
        for phase in PAIR_PHASES {
            if current(data_dir, repo, phase, pair)? == Current::Edited {
                let path = hook_script_path(phase, data_dir, repo);
                // Replaced, so a link at the .prev path is never followed.
                private_fs::replace_file(&prev_path(&path), &fs::read(&path)?)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = prepared {
        for (tmp, _) in &staged {
            let _ = fs::remove_file(tmp);
        }
        return Err(e);
    }
    for (tmp, path) in &staged {
        fs::rename(tmp, path)?;
    }
    let toml_path = local_hooks_path(data_dir, repo);
    let mut file = load_file(&toml_path)?.unwrap_or_default();
    file.start.scripts = vec![canonical_rel(HookScriptPhase::Start)];
    file.stop.scripts = vec![canonical_rel(HookScriptPhase::Stop)];
    write_hooks_toml(&toml_path, &file)
}

fn prev_path(path: &Path) -> std::path::PathBuf {
    let mut prev = path.as_os_str().to_owned();
    prev.push(".prev");
    prev.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{ensure_hook_script, local_hooks_base, HookTrust, HooksConfig};

    fn dirs() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&data).unwrap();
        (tmp, repo, data)
    }

    fn listed(data: &Path) -> (Vec<String>, Vec<String>, Vec<String>) {
        let f = load_file(&local_hooks_path(data, "p")).unwrap().unwrap();
        (f.setup.scripts, f.start.scripts, f.stop.scripts)
    }

    #[test]
    fn missing_or_template_scripts_are_untouched() {
        let (_tmp, _repo, data) = dirs();
        assert!(
            !pair_needs_confirm(&data, "p", &SBX).unwrap(),
            "nothing yet"
        );
        ensure_hook_script(HookScriptPhase::Start, &data, "p").unwrap();
        ensure_hook_script(HookScriptPhase::Stop, &data, "p").unwrap();
        assert!(!pair_needs_confirm(&data, "p", &SBX).unwrap(), "templates");
        write_script_pair(&data, "p", &SBX).unwrap();
        assert!(
            !pair_needs_confirm(&data, "p", &SBX).unwrap(),
            "the pair itself"
        );
    }

    #[test]
    fn an_edited_script_or_another_listed_one_asks() {
        let (_tmp, _repo, data) = dirs();
        let stop = ensure_hook_script(HookScriptPhase::Stop, &data, "p").unwrap();
        fs::write(&stop, "#!/bin/sh\necho mine\n").unwrap();
        assert!(pair_needs_confirm(&data, "p", &SBX).unwrap());
        assert!(!pair_drops_listed_scripts(&data, "p").unwrap());

        let (_tmp, _repo, data) = dirs();
        let toml = local_hooks_path(&data, "p");
        fs::create_dir_all(toml.parent().unwrap()).unwrap();
        fs::write(
            &toml,
            "[start]\nscripts = [\"scripts/start.sh\", \"scripts/more.sh\"]\n",
        )
        .unwrap();
        assert!(pair_needs_confirm(&data, "p", &SBX).unwrap());
        assert!(pair_drops_listed_scripts(&data, "p").unwrap());
    }

    #[test]
    fn writing_a_fresh_pair_lists_exactly_it() {
        let (tmp, _repo, data) = dirs();
        ensure_hook_script(HookScriptPhase::Setup, &data, "p").unwrap();
        write_script_pair(&data, "p", &SBX).unwrap();
        let start = hook_script_path(HookScriptPhase::Start, &data, "p");
        let stop = hook_script_path(HookScriptPhase::Stop, &data, "p");
        assert_eq!(fs::read_to_string(&start).unwrap(), SBX.start);
        assert_eq!(fs::read_to_string(&stop).unwrap(), SBX.stop);
        assert_eq!(
            listed(&data),
            (
                vec!["scripts/setup.sh".to_string()],
                vec!["scripts/start.sh".to_string()],
                vec!["scripts/stop.sh".to_string()]
            )
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&start, &stop] {
                assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
        // Nothing outside the data folder, and no .prev for untouched scripts.
        let top: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(top.len(), 2, "{top:?}");
        assert!(fs::read_dir(tmp.path().join("repo"))
            .unwrap()
            .next()
            .is_none());
        assert!(!prev_path(&start).exists());
        assert!(!prev_path(&stop).exists());
    }

    #[test]
    fn replacing_keeps_edited_scripts_as_unlisted_prev_copies() {
        let (_tmp, _repo, data) = dirs();
        let start = ensure_hook_script(HookScriptPhase::Start, &data, "p").unwrap();
        fs::write(&start, "#!/bin/sh\necho my start\n").unwrap();
        fs::write(prev_path(&start), "older\n").unwrap();
        let toml = local_hooks_path(&data, "p");
        fs::write(&toml, "[start]\nscripts = [\"scripts/start.sh\", \"scripts/extra.sh\"]\n[stop]\nscripts = [\"scripts/other-stop.sh\"]\n").unwrap();
        write_script_pair(&data, "p", &SBX).unwrap();
        assert_eq!(
            fs::read_to_string(prev_path(&start)).unwrap(),
            "#!/bin/sh\necho my start\n"
        );
        let stop = hook_script_path(HookScriptPhase::Stop, &data, "p");
        assert!(!prev_path(&stop).exists(), "no stop.sh existed");
        let (_, start_list, stop_list) = listed(&data);
        assert_eq!(start_list, ["scripts/start.sh"]);
        assert_eq!(stop_list, ["scripts/stop.sh"]);
        assert!(fs::read_to_string(&toml).unwrap().find(".prev").is_none());
        assert!(local_hooks_base(&data, "p")
            .join("scripts/start.sh.prev")
            .is_file());
    }

    #[test]
    fn a_failed_write_leaves_the_current_pair_as_it_was() {
        let (_tmp, _repo, data) = dirs();
        let start = ensure_hook_script(HookScriptPhase::Start, &data, "p").unwrap();
        let stop = ensure_hook_script(HookScriptPhase::Stop, &data, "p").unwrap();
        fs::write(&start, "#!/bin/sh\necho my start\n").unwrap();
        fs::write(&stop, "#!/bin/sh\necho my stop\n").unwrap();
        let toml = local_hooks_path(&data, "p");
        fs::write(&toml, "[start]\nscripts = [\"scripts/start.sh\", \"scripts/more.sh\"]\n").unwrap();
        // stop.sh.tmp cannot be written: a folder is in its way.
        let mut blocker = stop.as_os_str().to_owned();
        blocker.push(".tmp");
        fs::create_dir_all(std::path::PathBuf::from(blocker)).unwrap();
        assert!(write_script_pair(&data, "p", &SBX).is_err());
        assert_eq!(fs::read_to_string(&start).unwrap(), "#!/bin/sh\necho my start\n");
        assert_eq!(fs::read_to_string(&stop).unwrap(), "#!/bin/sh\necho my stop\n");
        assert!(fs::read_to_string(&toml).unwrap().contains("scripts/more.sh"));
        let mut start_tmp = start.as_os_str().to_owned();
        start_tmp.push(".tmp");
        assert!(!std::path::PathBuf::from(start_tmp).exists(), "its staged copy is cleaned up");
    }

    #[test]
    fn writing_the_pair_asks_for_approval_again() {
        let (_tmp, repo, data) = dirs();
        ensure_hook_script(HookScriptPhase::Start, &data, "p").unwrap();
        ensure_hook_script(HookScriptPhase::Stop, &data, "p").unwrap();
        let Err(HooksError::Untrusted { key, print, .. }) =
            HooksConfig::load_trusted(&repo, &data, "p")
        else {
            panic!("new scripts are not approved yet");
        };
        HookTrust::approve(&data, &key, &print).unwrap();
        assert!(HooksConfig::load_trusted(&repo, &data, "p").is_ok());
        write_script_pair(&data, "p", &SBX).unwrap();
        assert!(matches!(
            HooksConfig::load_trusted(&repo, &data, "p"),
            Err(HooksError::Untrusted { .. })
        ));
    }

    #[test]
    fn writing_the_identical_pair_again_keeps_its_approval() {
        let (_tmp, repo, data) = dirs();
        write_script_pair(&data, "p", &SBX).unwrap();
        let Err(HooksError::Untrusted { key, print, .. }) =
            HooksConfig::load_trusted(&repo, &data, "p")
        else {
            panic!("the new pair is not approved yet");
        };
        HookTrust::approve(&data, &key, &print).unwrap();
        write_script_pair(&data, "p", &SBX).unwrap();
        assert!(
            HooksConfig::load_trusted(&repo, &data, "p").is_ok(),
            "same bytes, same lists: no new prompt"
        );
    }

    #[test]
    fn each_script_says_what_it_sends_where_on_line_two() {
        for pair in READY_MADE {
            for script in [pair.start, pair.stop] {
                let mut lines = script.lines();
                assert_eq!(lines.next(), Some("#!/usr/bin/env bash"), "{}", pair.key);
                assert!(lines.next().unwrap().starts_with("# Sends"), "{}", pair.key);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_scripts_parse_with_bash() {
        let tmp = tempfile::tempdir().unwrap();
        for pair in READY_MADE {
            for (name, script) in [("start", pair.start), ("stop", pair.stop)] {
                let path = tmp.path().join(format!("{}-{name}.sh", pair.key));
                fs::write(&path, script).unwrap();
                let out = std::process::Command::new("bash")
                    .arg("-n")
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}: {}",
                    path.display(),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}
