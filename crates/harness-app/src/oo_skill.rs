//! The `openorchestra-oo` agent skill: a short SKILL.md that tells any agent
//! how to use `oo`, installed into the user-level skill folders of the
//! agent CLIs the user has, so agents learn about `oo` on demand instead of
//! from a first message nobody asked for.
//!
//! Where it goes, for each tool whose home folder already exists (no home is
//! created for a tool the user doesn't have):
//! - `~/.claude/skills/openorchestra-oo/` — Claude Code.
//! - `~/.agents/skills/openorchestra-oo/` — the shared user skills folder
//!   (OpenCode, Pi and others).
//! - `~/.gemini/antigravity-cli/skills/openorchestra-oo/` — Antigravity.
//! - `~/.codex/skills/openorchestra-oo/` — Codex (`$CODEX_HOME/skills`,
//!   default `~/.codex/skills`, per codex-cli 0.173). Recent Codex may also
//!   read `~/.agents/skills` and then list the skill twice; it is the same
//!   text either way.
//!
//! These are the user's folders, so the installer only ever touches a skill
//! folder that carries our marker file (or doesn't exist yet), and rewrites
//! SKILL.md only when its content differs. A `skills` folder that is a link
//! (dotfiles) is followed: it is the user's own home configuration. Our own
//! folder, its marker and SKILL.md are never followed: a link there is left
//! alone. Settings →
//! Agents → "Teach agents the oo command" turns it off, which removes our
//! marked folders.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// The skill's folder name (and its frontmatter `name`).
pub(crate) const SKILL_NAME: &str = "openorchestra-oo";

/// The skill, embedded so a packaged app carries it.
pub(crate) const SKILL_MD: &str = include_str!("../resources/openorchestra-oo/SKILL.md");

/// Our marker in the skill folder: only a folder holding it is ours to
/// update or remove.
pub(crate) const MARKER: &str = ".openorchestra";

const MARKER_TEXT: &str = "This folder is installed and kept up to date by openOrchestra \
(Settings → Agents → Teach agents the oo command). Delete this file to keep your own copy; \
openOrchestra will then leave the folder alone.\n";

/// `(tool home, skills folder)` for every agent CLI we teach, under `home`.
pub(crate) fn skill_roots(home: &Path) -> Vec<(PathBuf, PathBuf)> {
    let claude = home.join(".claude");
    let agents = home.join(".agents");
    let antigravity = home.join(".gemini").join("antigravity-cli");
    let codex = home.join(".codex");
    [claude, agents, antigravity, codex]
        .into_iter()
        .map(|tool| {
            let skills = tool.join("skills");
            (tool, skills)
        })
        .collect()
}

/// What happened to one tool's copy of the skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Installed,
    Updated,
    Unchanged,
    Removed,
    /// Nothing there, nothing to do.
    Absent,
    /// The tool's home folder doesn't exist: the user doesn't have it.
    NoTool,
    /// Left alone: not ours, or a symlink.
    Refused(String),
}

/// Install (`enabled`) or remove our skill for every tool under `home`.
/// Returns each skill folder with what happened to it.
pub(crate) fn sync(home: &Path, enabled: bool) -> Vec<(PathBuf, Outcome)> {
    skill_roots(home)
        .into_iter()
        .map(|(tool, skills)| {
            let dir = skills.join(SKILL_NAME);
            let outcome = sync_one(&tool, &skills, &dir, enabled)
                .unwrap_or_else(|e| Outcome::Refused(e.to_string()));
            (dir, outcome)
        })
        .collect()
}

/// [`sync`] for the user's home, on a background thread, logging what it
/// changed. Called at app start and when the setting changes.
pub(crate) fn sync_in_background(enabled: bool) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    // A quick on-off-on runs one sync at a time, each for the latest
    // setting, so the folders end up matching the switch.
    static WANTED: AtomicBool = AtomicBool::new(true);
    static RUNNING: Mutex<()> = Mutex::new(());
    WANTED.store(enabled, Ordering::SeqCst);
    let Some(home) = user_home() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("oo-skill".into())
        .spawn(move || {
            let _one_at_a_time = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
            for (dir, outcome) in sync(&home, WANTED.load(Ordering::SeqCst)) {
                match outcome {
                    Outcome::Installed | Outcome::Updated | Outcome::Removed => {
                        log::info!("oo skill {}: {outcome:?}", dir.display())
                    }
                    Outcome::Refused(why) => {
                        log::warn!("oo skill left {} alone: {why}", dir.display())
                    }
                    Outcome::Unchanged | Outcome::Absent | Outcome::NoTool => {}
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("oo skill: could not start its thread: {e}");
    }
}

fn user_home() -> Option<PathBuf> {
    crate::platform::home_vars(crate::platform::OS)
        .iter()
        .find_map(|var| std::env::var_os(var).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn refused(path: &Path, why: &str) -> Outcome {
    Outcome::Refused(format!("{} {why}", path.display()))
}

fn sync_one(tool: &Path, skills: &Path, dir: &Path, enabled: bool) -> io::Result<Outcome> {
    // `is_dir` follows a link: a tool home that is a link (dotfiles) is
    // still the user's home for that tool.
    if !tool.is_dir() {
        return Ok(Outcome::NoTool);
    }
    match fs::symlink_metadata(skills) {
        // A link to the user's own skills folder (dotfiles) is theirs too.
        Ok(m) if m.file_type().is_symlink() && !skills.is_dir() => {
            return Ok(refused(skills, "is a link to no folder"));
        }
        Ok(m) if !m.file_type().is_symlink() && !m.is_dir() => {
            return Ok(refused(skills, "is not a folder"));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !enabled {
                return Ok(Outcome::Absent);
            }
            fs::create_dir(skills)?;
        }
        Err(e) => return Err(e),
    }
    let existing = match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() => return Ok(refused(dir, "is a link")),
        Ok(m) if !m.is_dir() => return Ok(refused(dir, "is not a folder")),
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if !existing {
        if !enabled {
            return Ok(Outcome::Absent);
        }
        fs::create_dir(dir)?;
        if let Err(e) = write_new(&dir.join(MARKER), MARKER_TEXT) {
            // Without its marker the folder would look like the user's.
            let _ = fs::remove_dir(dir);
            return Err(e);
        }
        write_new(&dir.join("SKILL.md"), SKILL_MD)?;
        return Ok(Outcome::Installed);
    }
    let marker = dir.join(MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Ok(refused(&marker, "is not a plain file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(refused(dir, "has no openOrchestra marker: not ours"));
        }
        Err(e) => return Err(e),
    }
    let skill = dir.join("SKILL.md");
    let current = match fs::symlink_metadata(&skill) {
        Ok(m) if m.is_file() => Some(fs::read_to_string(&skill).unwrap_or_default()),
        Ok(_) => return Ok(refused(&skill, "is not a plain file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if !enabled {
        if current.is_some() {
            fs::remove_file(&skill)?;
        }
        fs::remove_file(&marker)?;
        // Not recursive: anything the user added keeps the folder, and the
        // marker goes back so it stays ours (turning the skill on again
        // reinstalls it there).
        return Ok(match fs::remove_dir(dir) {
            Ok(()) => Outcome::Removed,
            Err(_) => {
                write_new(&marker, MARKER_TEXT)?;
                refused(dir, "holds other files; kept them")
            }
        });
    }
    if current.as_deref() == Some(SKILL_MD) {
        return Ok(Outcome::Unchanged);
    }
    replace(&skill, SKILL_MD)?;
    Ok(Outcome::Updated)
}

/// Create `path`, failing if anything (a link included) is already there.
fn write_new(path: &Path, body: &str) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(body.as_bytes())
}

/// Replace `path` through a temp file in its folder, so a reader never sees
/// half a skill. The rename replaces the entry; it never follows a link.
fn replace(path: &Path, body: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(body.as_bytes())?;
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp home with the given tool homes made.
    fn home_with(tools: &[&str]) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        for t in tools {
            fs::create_dir_all(home.path().join(t)).unwrap();
        }
        home
    }

    const ALL: [&str; 4] = [".claude", ".agents", ".gemini/antigravity-cli", ".codex"];

    fn skill_in(home: &Path, tool: &str) -> PathBuf {
        home.join(tool).join("skills").join(SKILL_NAME)
    }

    #[test]
    fn the_skill_names_itself_and_says_when_to_use_it() {
        assert!(SKILL_MD.starts_with("---\nname: openorchestra-oo\ndescription: "));
        assert!(SKILL_MD.contains("HARNESS_OO_TOKEN"));
        assert!(SKILL_MD.contains("oo reply <id> \"<answer>\""));
        assert!(SKILL_MD.lines().count() <= 80);
    }

    #[test]
    fn skill_installs_into_each_tool_home() {
        let home = home_with(&ALL);
        let out = sync(home.path(), true);
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|(_, o)| *o == Outcome::Installed), "{out:?}");
        for tool in ALL {
            let dir = skill_in(home.path(), tool);
            assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), SKILL_MD);
            assert!(dir.join(MARKER).is_file());
        }
    }

    #[test]
    fn skill_install_is_idempotent() {
        let home = home_with(&[".claude"]);
        sync(home.path(), true);
        let skill = skill_in(home.path(), ".claude").join("SKILL.md");
        let before = fs::metadata(&skill).unwrap().modified().unwrap();
        let out = sync(home.path(), true);
        assert_eq!(out[0].1, Outcome::Unchanged);
        assert_eq!(fs::metadata(&skill).unwrap().modified().unwrap(), before);
        // An outdated copy of ours is brought up to date.
        fs::write(&skill, "old").unwrap();
        assert_eq!(sync(home.path(), true)[0].1, Outcome::Updated);
        assert_eq!(fs::read_to_string(&skill).unwrap(), SKILL_MD);
    }

    #[test]
    fn skill_install_refuses_a_foreign_folder() {
        let home = home_with(&[".claude"]);
        let dir = skill_in(home.path(), ".claude");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "the user's own").unwrap();
        let out = sync(home.path(), true);
        assert!(matches!(out[0].1, Outcome::Refused(_)), "{out:?}");
        assert_eq!(
            fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            "the user's own"
        );
        // Nor is it removed when the setting goes off.
        assert!(matches!(sync(home.path(), false)[0].1, Outcome::Refused(_)));
        assert!(dir.join("SKILL.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn skill_install_refuses_links_to_its_own_files_but_follows_a_linked_skills_folder() {
        use std::os::unix::fs::symlink;
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("target.md");
        fs::write(&target, "not yours").unwrap();

        // Our folder is a link.
        let home = home_with(&[".claude"]);
        fs::create_dir_all(home.path().join(".claude/skills")).unwrap();
        symlink(elsewhere.path(), skill_in(home.path(), ".claude")).unwrap();
        assert!(matches!(sync(home.path(), true)[0].1, Outcome::Refused(_)));
        assert!(matches!(sync(home.path(), false)[0].1, Outcome::Refused(_)));
        assert!(!elsewhere.path().join("SKILL.md").exists());
        assert!(!elsewhere.path().join(MARKER).exists());

        // Our marked folder's SKILL.md is a link.
        let home = home_with(&[".claude"]);
        sync(home.path(), true);
        let skill = skill_in(home.path(), ".claude").join("SKILL.md");
        fs::remove_file(&skill).unwrap();
        symlink(&target, &skill).unwrap();
        assert!(matches!(sync(home.path(), true)[0].1, Outcome::Refused(_)));
        assert!(matches!(sync(home.path(), false)[0].1, Outcome::Refused(_)));
        assert_eq!(fs::read_to_string(&target).unwrap(), "not yours");

        // The skills folder itself is a link (dotfiles): followed, since it
        // is the user's own; our folder inside it is still ours.
        let dotfiles = tempfile::tempdir().unwrap();
        let home = home_with(&[".claude"]);
        symlink(dotfiles.path(), home.path().join(".claude/skills")).unwrap();
        assert_eq!(sync(home.path(), true)[0].1, Outcome::Installed);
        let ours = dotfiles.path().join(SKILL_NAME);
        assert_eq!(fs::read_to_string(ours.join("SKILL.md")).unwrap(), SKILL_MD);
        assert_eq!(sync(home.path(), true)[0].1, Outcome::Unchanged);
        assert_eq!(sync(home.path(), false)[0].1, Outcome::Removed);
        assert!(!ours.exists());
        assert!(dotfiles.path().is_dir());
        // A link to nothing is left alone.
        let home = home_with(&[".claude"]);
        symlink(home.path().join("gone"), home.path().join(".claude/skills")).unwrap();
        assert!(matches!(sync(home.path(), true)[0].1, Outcome::Refused(_)));
    }

    #[test]
    fn a_folder_kept_for_the_users_files_is_still_ours() {
        let home = home_with(&[".claude"]);
        sync(home.path(), true);
        let dir = skill_in(home.path(), ".claude");
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        // Off: the skill goes, the user's file and the folder stay.
        assert!(matches!(sync(home.path(), false)[0].1, Outcome::Refused(_)));
        assert!(!dir.join("SKILL.md").exists());
        assert!(dir.join("notes.txt").exists());
        // On again: reinstalled, not refused as someone else's folder.
        assert_eq!(sync(home.path(), true)[0].1, Outcome::Updated);
        assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), SKILL_MD);
        assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine");
    }

    #[test]
    fn turning_off_removes_our_folders_only() {
        let home = home_with(&ALL);
        sync(home.path(), true);
        let foreign = home.path().join(".claude/skills/someone-else");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("SKILL.md"), "x").unwrap();
        let out = sync(home.path(), false);
        assert!(out.iter().all(|(_, o)| *o == Outcome::Removed), "{out:?}");
        for tool in ALL {
            assert!(!skill_in(home.path(), tool).exists());
            // The skills folders stay; they may hold the user's skills.
            assert!(home.path().join(tool).join("skills").is_dir());
        }
        assert!(foreign.join("SKILL.md").exists());
        // Off again: nothing to do.
        assert!(
            sync(home.path(), false)
                .iter()
                .all(|(_, o)| *o == Outcome::Absent)
        );
    }

    #[test]
    fn missing_tool_homes_are_skipped() {
        let home = home_with(&[".agents"]);
        let out = sync(home.path(), true);
        let by_dir = |tool: &str| {
            out.iter()
                .find(|(d, _)| *d == skill_in(home.path(), tool))
                .map(|(_, o)| o.clone())
                .unwrap()
        };
        assert_eq!(by_dir(".agents"), Outcome::Installed);
        assert_eq!(by_dir(".claude"), Outcome::NoTool);
        assert_eq!(by_dir(".gemini/antigravity-cli"), Outcome::NoTool);
        assert_eq!(by_dir(".codex"), Outcome::NoTool);
        assert!(!home.path().join(".claude").exists());
        assert!(!home.path().join(".gemini").exists());
        assert!(!home.path().join(".codex").exists());
    }
}
