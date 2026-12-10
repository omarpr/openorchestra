//! Ready-made start and stop script pairs the scripts editor offers.
//!
//! Each pair is two bash scripts kept in `ready-scripts/<id>/` and built
//! into the app. Choosing one writes them over the project's canonical
//! `start.sh` and `stop.sh` and makes those the project's only start and stop
//! scripts; setup and teardown are left as they are. After that they are the
//! project's own scripts, edited and approved like any other.
//!
//! Adding a pair is one more [`ReadyPair`] entry and its two files.

use std::fs;
use std::path::Path;

use crate::hooks::{
    canonical_rel, hook_script_path, load_file, local_hooks_path, script_template,
    write_hooks_toml, HookScriptPhase, HooksError,
};

/// A ready-made start and stop script pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyPair {
    /// Stable id, also the folder under `ready-scripts/`.
    pub id: &'static str,
    /// Shown in the menu.
    pub label: &'static str,
    /// One line shown beside the label.
    pub hint: &'static str,
    /// The start script's text.
    pub start: &'static str,
    /// The stop script's text.
    pub stop: &'static str,
}

const PAIRS: &[ReadyPair] = &[ReadyPair {
    id: "fly",
    label: "Fly",
    hint: "Deploys a snapshot to Fly.io; Redeploy updates it",
    start: include_str!("../ready-scripts/fly/start.sh"),
    stop: include_str!("../ready-scripts/fly/stop.sh"),
}];

/// Every ready-made pair, in menu order.
pub fn ready_pairs() -> &'static [ReadyPair] {
    PAIRS
}

/// The pair with `id`.
pub fn ready_pair(id: &str) -> Option<&'static ReadyPair> {
    PAIRS.iter().find(|p| p.id == id)
}

/// Whether writing a pair would lose nothing: neither the start nor the stop
/// phase lists a script, or each lists only its canonical file and that file
/// is missing or still the blank template.
pub fn env_phases_untouched(data_dir: &Path, repo: &str) -> Result<bool, HooksError> {
    let file = load_file(&local_hooks_path(data_dir, repo))?.unwrap_or_default();
    for (phase, list) in [
        (HookScriptPhase::Start, &file.start.scripts),
        (HookScriptPhase::Stop, &file.stop.scripts),
    ] {
        match list.as_slice() {
            [] => {}
            [only] if *only == canonical_rel(phase) => {
                match fs::read(hook_script_path(phase, data_dir, repo)) {
                    Ok(bytes) if bytes != script_template(phase).as_bytes() => return Ok(false),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(HooksError::Io(e)),
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Write `pair` as the project's start and stop scripts: both canonical
/// files (whole or not at all, mode 700 on unix), then the hooks file's start
/// and stop lists set to just those, keeping setup and teardown. Only ever
/// writes under `data_dir`.
pub fn write_ready_pair(data_dir: &Path, repo: &str, pair: &ReadyPair) -> Result<(), HooksError> {
    for (phase, text) in [
        (HookScriptPhase::Start, pair.start),
        (HookScriptPhase::Stop, pair.stop),
    ] {
        write_script(&hook_script_path(phase, data_dir, repo), text)?;
    }
    let toml_path = local_hooks_path(data_dir, repo);
    let mut file = load_file(&toml_path)?.unwrap_or_default();
    file.start.scripts = vec![canonical_rel(HookScriptPhase::Start)];
    file.stop.scripts = vec![canonical_rel(HookScriptPhase::Stop)];
    write_hooks_toml(&toml_path, &file)
}

fn write_script(path: &Path, text: &str) -> Result<(), HooksError> {
    // Private and runnable by this user only, made whole with that mode,
    // then renamed in.
    if let Some(parent) = path.parent() {
        os_compat::private_fs::create_private_dirs(parent)?;
    }
    os_compat::private_fs::replace_file_with_mode(path, text.as_bytes(), 0o700)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{ensure_hook_script, HooksConfig, HooksFile};

    fn fly() -> &'static ReadyPair {
        ready_pair("fly").expect("the fly pair")
    }

    #[test]
    fn each_script_says_first_what_it_sends_where() {
        for pair in ready_pairs() {
            for text in [pair.start, pair.stop] {
                let mut lines = text.lines();
                assert_eq!(lines.next(), Some("#!/usr/bin/env bash"), "{}", pair.id);
                assert!(lines.next().is_some_and(|l| l.starts_with("# Sends")), "{}", pair.id);
            }
        }
    }

    #[test]
    fn pair_text_follows_the_app_text_style() {
        for pair in ready_pairs() {
            for text in [pair.label, pair.hint, pair.start, pair.stop] {
                assert!(!text.contains('\u{2014}'), "{}: no em-dashes", pair.id);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn each_script_parses_as_bash_and_as_macos_bash_3() {
        let dir = tempfile::tempdir().unwrap();
        let mut shells = vec!["bash"];
        if Path::new("/bin/bash").exists() {
            shells.push("/bin/bash");
        }
        for pair in ready_pairs() {
            for (name, text) in [("start.sh", pair.start), ("stop.sh", pair.stop)] {
                let path = dir.path().join(format!("{}-{name}", pair.id));
                fs::write(&path, text).unwrap();
                for shell in &shells {
                    let out = std::process::Command::new(shell)
                        .arg("-n")
                        .arg(&path)
                        .output()
                        .unwrap();
                    assert!(
                        out.status.success(),
                        "{shell} -n {}: {}",
                        path.display(),
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
            }
        }
    }

    #[test]
    fn writing_a_pair_sets_start_and_stop_and_keeps_setup_and_teardown() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        ensure_hook_script(HookScriptPhase::Setup, data, "web").unwrap();
        ensure_hook_script(HookScriptPhase::Teardown, data, "web").unwrap();
        // Extra start and stop entries are replaced.
        let toml_path = local_hooks_path(data, "web");
        let mut file = load_file(&toml_path).unwrap().unwrap();
        file.start.scripts = vec!["scripts/start.sh".into(), "scripts/other.sh".into()];
        file.stop.scripts = vec!["scripts/old-stop.sh".into()];
        write_hooks_toml(&toml_path, &file).unwrap();

        write_ready_pair(data, "web", fly()).unwrap();

        let start = hook_script_path(HookScriptPhase::Start, data, "web");
        let stop = hook_script_path(HookScriptPhase::Stop, data, "web");
        assert_eq!(fs::read_to_string(&start).unwrap(), fly().start);
        assert_eq!(fs::read_to_string(&stop).unwrap(), fly().stop);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&start, &stop] {
                assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
        let file = load_file(&toml_path).unwrap().unwrap();
        assert_eq!(
            file,
            HooksFile {
                setup: crate::HookPhase { scripts: vec!["scripts/setup.sh".into()] },
                teardown: crate::HookPhase { scripts: vec!["scripts/teardown.sh".into()] },
                start: crate::HookPhase { scripts: vec!["scripts/start.sh".into()] },
                stop: crate::HookPhase { scripts: vec!["scripts/stop.sh".into()] },
            }
        );
        // No temp files are left behind.
        let leftovers: Vec<_> = fs::read_dir(start.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn a_new_project_and_the_blank_templates_are_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        assert!(env_phases_untouched(data, "web").unwrap(), "no hooks file");
        ensure_hook_script(HookScriptPhase::Setup, data, "web").unwrap();
        assert!(env_phases_untouched(data, "web").unwrap(), "setup only");
        ensure_hook_script(HookScriptPhase::Start, data, "web").unwrap();
        ensure_hook_script(HookScriptPhase::Stop, data, "web").unwrap();
        assert!(env_phases_untouched(data, "web").unwrap(), "blank templates");
        // Listed but missing on disk.
        fs::remove_file(hook_script_path(HookScriptPhase::Stop, data, "web")).unwrap();
        assert!(env_phases_untouched(data, "web").unwrap(), "missing file");
    }

    #[test]
    fn an_edited_or_extra_script_is_not_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let start = ensure_hook_script(HookScriptPhase::Start, data, "web").unwrap();
        fs::write(&start, "#!/bin/sh\necho mine\n").unwrap();
        assert!(!env_phases_untouched(data, "web").unwrap(), "edited start");

        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        ensure_hook_script(HookScriptPhase::Stop, data, "web").unwrap();
        let toml_path = local_hooks_path(data, "web");
        let mut file = load_file(&toml_path).unwrap().unwrap();
        file.stop.scripts.push("scripts/more.sh".into());
        write_hooks_toml(&toml_path, &file).unwrap();
        assert!(!env_phases_untouched(data, "web").unwrap(), "extra stop entry");

        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        write_ready_pair(data, "web", fly()).unwrap();
        assert!(!env_phases_untouched(data, "web").unwrap(), "a pair already there");
    }

    #[test]
    fn writing_a_pair_needs_a_new_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        ensure_hook_script(HookScriptPhase::Start, &data, "web").unwrap();
        // Name the variant only. Debug of this Result includes the script
        // text shown for approval, and a failed script's stderr.
        let (key, print) = match HooksConfig::load_trusted(&repo, &data, "web") {
            Err(HooksError::Untrusted { key, print, .. }) => (key, print),
            Ok(_) => panic!("expected an approval prompt, got a trusted config"),
            Err(HooksError::Io(_)) => panic!("expected an approval prompt, got an io error"),
            Err(HooksError::Parse(_)) => panic!("expected an approval prompt, got a parse error"),
            Err(HooksError::ScriptFailed { .. }) => {
                panic!("expected an approval prompt, got a script failure")
            }
        };
        crate::HookTrust::approve(&data, &key, &print).unwrap();
        assert!(HooksConfig::load_trusted(&repo, &data, "web").is_ok());

        write_ready_pair(&data, "web", fly()).unwrap();
        match HooksConfig::load_trusted(&repo, &data, "web") {
            // Not assert_ne: its failure output would print both scripts.
            Err(HooksError::Untrusted { print: new, .. }) => {
                assert!(new != print, "the new scripts should need a new approval");
            }
            Ok(_) => panic!("expected the new scripts to need approval, got a trusted config"),
            Err(HooksError::Io(_)) => {
                panic!("expected the new scripts to need approval, got an io error")
            }
            Err(HooksError::Parse(_)) => {
                panic!("expected the new scripts to need approval, got a parse error")
            }
            Err(HooksError::ScriptFailed { .. }) => {
                panic!("expected the new scripts to need approval, got a script failure")
            }
        }
    }
}
