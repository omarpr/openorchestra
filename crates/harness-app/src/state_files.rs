//! Private, atomic writes for the app's state under `~/.openorchestra`.
//!
//! macOS home folders are world-traversable by default (`drwxr-xr-x`), so
//! files written with default permissions there are readable by every other
//! account on the Mac. The state folder holds project paths, review comments,
//! the agent launch overrides, and per-task broker keys, so it is kept to this
//! user: the folder at `0700`, and files at `0600`.
//!
//! Writes go through a temp file and a rename, so a crash mid-write never
//! leaves a truncated `prefs.json` that silently resets every setting.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Folders of the state folder the repair pass leaves alone: worktrees are
/// the user's projects (their files keep their own modes), and language
/// servers are downloaded programs.
const NOT_REPAIRED: &[&str] = &["worktrees", "language-servers"];

/// Whether the repair pass leaves `path` alone: a [`NOT_REPAIRED`] folder,
/// or an environment's `state/` folder (`HARNESS_ENV_DIR`), which holds
/// what the project's own start scripts keep.
fn not_repaired(dir: &Path, path: &Path) -> bool {
    if NOT_REPAIRED.iter().any(|name| path == dir.join(name)) {
        return true;
    }
    path.file_name().is_some_and(|n| n == "state")
        && path.parent().and_then(Path::parent) == Some(dir.join("environments").as_path())
}

/// How much the repair pass looks at: each folder directly in the state
/// folder and each one in those (a task's folder, say) gets its own share,
/// so a huge folder an agent left can't keep the others from being
/// repaired, and the whole walk stops at an overall limit, so it always
/// ends.
const REPAIR_LIMITS: os_compat::private_fs::Limits = os_compat::private_fs::Limits {
    share: 20_000,
    total: 200_000,
};

/// Restrict the state folder itself to this user. Called at startup, which
/// also fixes installs whose folder was created with default permissions;
/// what is below it is repaired by [`repair_in_background`].
pub fn secure_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// State an older build wrote open to others: take group and other access
/// off what is below `dir` now rather than waiting for each file's next
/// save. Never through a link, never into a repository, worktrees or
/// downloaded language servers. Runs on a thread of its own, so a large
/// state folder never holds up a launch.
pub fn repair_in_background(dir: PathBuf) -> Option<std::thread::JoinHandle<()>> {
    let shown = dir.display().to_string();
    std::thread::Builder::new()
        .name("state-repair".into())
        .spawn(move || repair(&dir))
        .map_err(|e| log::warn!("could not start repairing {shown}: {e}"))
        .ok()
}

fn repair(dir: &Path) {
    let walk = os_compat::private_fs::tighten_tree(dir, &|p: &Path| not_repaired(dir, p), REPAIR_LIMITS);
    if walk.total_cut {
        log::warn!(
            "{} holds more than {} entries; only the first were made private",
            dir.display(),
            REPAIR_LIMITS.total
        );
    } else if walk.share_cut {
        log::warn!(
            "a folder in {} holds more than {} entries; only the first were made private",
            dir.display(),
            REPAIR_LIMITS.share
        );
    }
}

/// [`secure_dir`] on the state folder at launch: `None` when it worked,
/// else the error note to show (the app carries on either way).
pub fn securing_note(dir: &Path) -> Option<String> {
    secure_dir(dir).err().map(|e| {
        format!(
            "Could not make {} private, so other accounts on this computer may be able to read it: {e}.",
            dir.display()
        )
    })
}

/// Write `bytes` to `path` readable by this user only, atomically; missing
/// folders are made 0700. For the app's own folders: in a folder an agent
/// can write, use [`os_compat::private_fs::write_private_under`].
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    os_compat::private_fs::write_private(path, bytes)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn state_is_private_and_replaces_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".openorchestra");
        secure_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);

        let f = dir.join("prefs.json");
        fs::write(&f, "old").unwrap(); // an older build's world-readable file
        write_private(&f, b"new").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "new");
        assert_eq!(
            mode(&f),
            0o600,
            "rewritten files must not keep the old mode"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn a_launch_leaves_the_apps_state_private_but_not_worktrees_or_links() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".openorchestra");
        // What an older build left: open folders and files below the root.
        let run = dir.join("tasks").join("t").join("factory").join("r1");
        fs::create_dir_all(&run).unwrap();
        fs::create_dir_all(dir.join("worktrees").join("app").join("w")).unwrap();
        fs::create_dir_all(dir.join("language-servers").join("x")).unwrap();
        let json = run.join("run.json");
        let script = dir.join("hooks").join("app").join("scripts").join("setup.sh");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        let in_worktree = dir.join("worktrees").join("app").join("w").join("main.rs");
        let server = dir.join("language-servers").join("x").join("bin");
        let env_state = dir.join("environments").join("oo-t-web").join("state");
        fs::create_dir_all(&env_state).unwrap();
        let env_data = env_state.join("db.sqlite");
        let env_report = dir.join("environments").join("oo-t-web").join("report");
        let outside = tmp.path().join("outside.txt");
        for f in [&json, &script, &in_worktree, &server, &env_data, &env_report, &outside] {
            fs::write(f, "x").unwrap();
            fs::set_permissions(f, fs::Permissions::from_mode(0o644)).unwrap();
        }
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, run.join("link")).unwrap();
        for d in [dir.join("tasks"), run.clone(), dir.join("worktrees").join("app")] {
            fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A file written now, into folders that are not there yet.
        let notes = dir.join("review").join("app").join("notes.md");
        secure_dir(&dir).unwrap();
        assert_eq!(mode(&json), 0o644, "the launch itself does not walk the state folder");
        repair_in_background(dir.clone()).expect("a repair thread").join().unwrap();
        write_private(&notes, b"notes").unwrap();

        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&json), 0o600);
        assert_eq!(mode(&notes), 0o600);
        assert_eq!(mode(&script), 0o700, "a script stays runnable");
        for d in [dir.join("tasks"), run.clone(), dir.join("review"), dir.join("review").join("app")] {
            assert_eq!(mode(&d), 0o700, "{}", d.display());
        }
        assert_eq!(mode(&in_worktree), 0o644, "worktrees keep their own modes");
        assert_eq!(mode(&dir.join("worktrees").join("app")), 0o755);
        assert_eq!(mode(&server), 0o644, "downloaded servers are left alone");
        assert_eq!(mode(&env_data), 0o644, "an environment's own state is left alone");
        assert_eq!(mode(&env_report), 0o600);
        assert_eq!(mode(&outside), 0o644, "a link is not followed");
    }

    #[test]
    fn a_root_that_cannot_be_made_private_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("home");
        fs::write(&file, "not a folder").unwrap();
        assert!(secure_dir(&file.join(".openorchestra")).is_err());
    }
}
