//! Moving a project's setup/teardown scripts out of its folder.
//!
//! Older versions kept them in the repo, at `.openorchestra/hooks.toml` and
//! `.openorchestra/scripts/`. They now live in the app's data folder
//! ([`crate::local_hooks_path`], [`crate::local_hooks_base`]).
//! [`move_repo_hooks_home`] copies them there. The repo copies that git
//! tracks are left alone (they are someone's commit): once the project has a
//! hooks file of its own they are no longer read. Untracked copies are
//! removed.
//!
//! A repo is not trusted to point us elsewhere: a symlinked `.openorchestra`,
//! `scripts` folder, hooks file or script refuses the move rather than being
//! followed, and nothing outside `.openorchestra/` is ever deleted.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::hooks::{
    committed_hooks_path, has_home_hooks, load_file, local_hooks_base, local_hooks_path,
    print_of, repo_hooks_base, write_hooks_toml, HooksFile,
};
use crate::runner::CommandRunner;

/// Records, in the project's hooks folder, which repo copies a move left
/// behind (a print of them), so running it again changes nothing.
pub(crate) const MOVED_MARKER: &str = ".moved-from-repo";

/// Where a move puts the repo's copies when the project already has hooks
/// of its own: `<data_dir>/hooks/<repo>/from-repo/`, then `from-repo-2/`,
/// `from-repo-3/`… so an earlier copy is never overwritten.
pub const FROM_REPO_DIR: &str = "from-repo";

/// Whether `name` is one of the reference folders a move makes
/// ([`FROM_REPO_DIR`], `from-repo-<n>`).
pub(crate) fn is_reference_dir(name: &str) -> bool {
    name == FROM_REPO_DIR
        || name
            .strip_prefix(FROM_REPO_DIR)
            .and_then(|n| n.strip_prefix('-'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// One file a move takes from a repo's `.openorchestra/` folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoHookFile {
    /// Relative to the repo root, e.g. `.openorchestra/scripts/setup.sh`.
    pub path: PathBuf,
    /// Git tracks it: a move leaves it in the repo (no longer used) rather
    /// than removing it.
    pub tracked: bool,
}

/// How a move went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    /// The scripts now live in the app's data folder.
    Moved,
    /// The project already had hooks of its own, which win: the repo's were
    /// copied to this folder for reference only.
    KeptForReference(PathBuf),
    /// Nothing in the repo to move, or it was moved already.
    NothingToMove,
    /// Nothing was moved or removed, for this reason.
    Refused(String),
}

/// What [`move_repo_hooks_home`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveReport {
    pub outcome: MoveOutcome,
    /// Repo files (relative to its root) left in place because git tracks
    /// them. They are no longer used.
    pub left_in_repo: Vec<PathBuf>,
    /// Repo files (relative to its root) removed after being copied.
    pub removed: Vec<PathBuf>,
}

impl MoveReport {
    fn with(outcome: MoveOutcome) -> Self {
        MoveReport {
            outcome,
            left_in_repo: Vec::new(),
            removed: Vec::new(),
        }
    }
}

/// Whether the project still keeps hooks in its folder that it uses: the repo
/// has `.openorchestra/hooks.toml` or `.openorchestra/scripts`, and the
/// project has no hooks file of its own (which would make them unused).
/// Only looks; reads no file contents.
pub fn legacy_repo_hooks(repo_root: &Path, data_dir: &Path, repo: &str) -> bool {
    !has_home_hooks(data_dir, repo) && repo_has_hooks(repo_root)
}

/// The repo has `.openorchestra/hooks.toml` or `.openorchestra/scripts`.
fn repo_has_hooks(repo_root: &Path) -> bool {
    let present = |p: PathBuf| fs::symlink_metadata(p).is_ok();
    present(committed_hooks_path(repo_root)) || present(repo_hooks_base(repo_root).join("scripts"))
}

/// Whether a move has something to do for the project: its scripts are
/// still in its folder and in use ([`legacy_repo_hooks`]), or it has hooks of
/// its own but its folder still holds copies git doesn't track (a move keeps
/// them for reference and removes them). Copies git tracks, alone, are
/// left be. Asks git, so call it off the UI thread.
pub fn repo_hooks_need_move<R: CommandRunner>(
    repo_root: &Path,
    data_dir: &Path,
    repo: &str,
    runner: &R,
) -> bool {
    if !repo_has_hooks(repo_root) {
        return false;
    }
    if !has_home_hooks(data_dir, repo) {
        return true;
    }
    plan(repo_root).is_ok_and(|plan| {
        plan.files
            .iter()
            .any(|rel| !tracked(runner, repo_root, &Path::new(".openorchestra").join(rel)))
    })
}

/// What a move would take from a repo, read but not yet copied.
#[derive(Debug, Default)]
struct Plan {
    /// The repo's hooks file, if it has one.
    toml: Option<HooksFile>,
    /// Files to copy, relative to `.openorchestra/` (`hooks.toml` included).
    files: BTreeSet<PathBuf>,
}

/// Refuse when `base/rel`, or any folder on the way to it, is a symlink.
fn no_symlink_below(base: &Path, rel: &Path) -> Result<(), String> {
    let mut at = base.to_path_buf();
    for c in rel.components() {
        at.push(c);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    ".openorchestra/{} is a symlink; scripts are only moved from real files in the project",
                    at.strip_prefix(base).unwrap_or(&at).display()
                ));
            }
            Ok(_) => {}
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

/// Every file under `dir` (relative to `base`), refusing any symlink.
fn walk_scripts(base: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("couldn't read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("couldn't read {}: {e}", dir.display()))?;
        let path = entry.path();
        let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                ".openorchestra/{} is a symlink; scripts are only moved from real files in the project",
                rel.display()
            ));
        } else if meta.is_dir() {
            walk_scripts(base, &path, out)?;
        } else if meta.is_file() {
            out.insert(rel);
        }
    }
    Ok(())
}

/// Read what a move would take from `repo_root`, refusing with a reason when
/// it can't be taken safely.
fn plan(repo_root: &Path) -> Result<Plan, String> {
    let base = repo_hooks_base(repo_root);
    let mut plan = Plan::default();
    match fs::symlink_metadata(&base) {
        Err(_) => return Ok(plan),
        Ok(m) if m.file_type().is_symlink() => {
            return Err(
                "its .openorchestra folder is a symlink; scripts are only moved from real files in the project"
                    .into(),
            );
        }
        Ok(m) if !m.is_dir() => return Ok(plan),
        Ok(_) => {}
    }
    no_symlink_below(&base, Path::new("hooks.toml"))?;
    no_symlink_below(&base, Path::new("scripts"))?;
    let scripts = base.join("scripts");
    if scripts.is_dir() {
        walk_scripts(&base, &scripts, &mut plan.files)?;
    }
    let toml_path = committed_hooks_path(repo_root);
    plan.toml = load_file(&toml_path).map_err(|e| e.to_string())?;
    let Some(toml) = plan.toml.clone() else {
        return Ok(plan);
    };
    plan.files.insert(PathBuf::from("hooks.toml"));
    // The old loader ran only plain relative paths inside `.openorchestra/`
    // and refused the whole file otherwise, so any other entry never ran:
    // moving it would make it run now.
    for entry in toml.all_scripts() {
        let p = Path::new(entry);
        let rel: PathBuf = p
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .collect();
        let plain = p
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            && !rel.as_os_str().is_empty();
        if !plain {
            return Err(format!(
                "hooks.toml lists {entry:?}, which isn't a path inside .openorchestra/, so it never ran; remove that entry, then move"
            ));
        }
        no_symlink_below(&base, &rel)?;
        let target = base.join(&rel);
        if target.is_dir() {
            return Err(format!("hooks.toml lists {entry:?}, which is a folder"));
        }
        // Copied to the same place under the project's hooks folder, so the
        // entry resolves the same from there, unchanged.
        if target.is_file() {
            plan.files.insert(rel);
        }
    }
    Ok(plan)
}

/// Whether git tracks `rel` in `repo_root`. Anything but a clear "no" (git
/// missing, not a repo) counts as tracked, so the file is left alone.
fn tracked<R: CommandRunner>(runner: &R, repo_root: &Path, rel: &Path) -> bool {
    let rel = rel.to_string_lossy().replace('\\', "/");
    match runner.run(
        Some(repo_root),
        "git",
        &["ls-files", "--error-unmatch", "--", &rel],
    ) {
        Ok(out) => out.status != Some(1),
        Err(_) => true,
    }
}

/// The files a move would take from `repo_root` (relative to its root) and
/// whether git tracks each, or why it would refuse. What the move dialog
/// lists, read the same way the move reads it.
pub fn scan_repo_hooks<R: CommandRunner>(
    repo_root: &Path,
    runner: &R,
) -> Result<Vec<RepoHookFile>, String> {
    let plan = plan(repo_root)?;
    Ok(plan
        .files
        .iter()
        .map(|rel| {
            let path = Path::new(".openorchestra").join(rel);
            RepoHookFile {
                tracked: tracked(runner, repo_root, &path),
                path,
            }
        })
        .collect())
}

/// A print of the repo files in `files` (relative to `.openorchestra/`),
/// with their contents.
fn files_print(base: &Path, files: &BTreeSet<PathBuf>) -> String {
    print_of(
        files
            .iter()
            .map(|rel| (rel.to_string_lossy().into_owned(), fs::read(base.join(rel)).ok())),
    )
}

/// Remove `dir` and the folders under it, deepest first, as far as they are
/// empty. Never follows a symlink.
fn remove_empty_dirs(dir: &Path) {
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            remove_empty_dirs(&entry.path());
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Copy `from` to `to`, keeping its owner's permissions (the executable
/// bit) but no one else's, never writing through a symlink already at `to`.
/// Missing folders are made 0700.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        os_compat::private_fs::create_private_dirs(parent)?;
    }
    let bytes = fs::read(from)?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(from)?.permissions().mode() & 0o700
    };
    #[cfg(not(unix))]
    let mode = 0o600;
    os_compat::private_fs::write_new_file(to, &bytes, mode)
}

/// Move a project's scripts from its folder (`<repo_root>/.openorchestra/`)
/// to the app's data folder (`<data_dir>/hooks/<repo>.toml` and
/// `<data_dir>/hooks/<repo>/`).
///
/// - With no hooks file of its own yet, the project's `hooks.toml` and its
///   scripts (those it lists under `.openorchestra/`, and everything under
///   `.openorchestra/scripts/`) are copied to the same relative places under
///   `<data_dir>/hooks/<repo>/`, executable bits kept. A hooks file with an
///   entry that never ran (outside `.openorchestra/`, `..`, absolute)
///   refuses the move.
/// - With one, that one wins: the repo's are copied to
///   `<data_dir>/hooks/<repo>/from-repo/` (or `from-repo-2/`…, never over an
///   earlier copy) for reference.
///
/// Then each repo copy git tracks is left in place, and the others are
/// removed, along with `.openorchestra/scripts` and `.openorchestra` once
/// empty. Nothing else is ever deleted. Running it again changes nothing.
/// The moved scripts are not approved to run: the trust prompt asks about
/// them as it would any project's.
pub fn move_repo_hooks_home<R: CommandRunner>(
    repo_root: &Path,
    data_dir: &Path,
    repo: &str,
    runner: &R,
) -> MoveReport {
    let plan = match plan(repo_root) {
        Ok(plan) => plan,
        Err(why) => return MoveReport::with(MoveOutcome::Refused(why)),
    };
    let base = repo_hooks_base(repo_root);
    if plan.files.is_empty() {
        // An empty `scripts` folder (git never tracks one) would keep the
        // project listed as having scripts in its folder.
        remove_empty_dirs(&base.join("scripts"));
        let _ = fs::remove_dir(&base);
        return MoveReport::with(MoveOutcome::NothingToMove);
    }
    let home_toml = local_hooks_path(data_dir, repo);
    let home_base = local_hooks_base(data_dir, repo);
    let marker = home_base.join(MOVED_MARKER);
    let has_home = has_home_hooks(data_dir, repo);
    if has_home && fs::read_to_string(&marker).ok() == Some(files_print(&base, &plan.files)) {
        return MoveReport::with(MoveOutcome::NothingToMove);
    }

    let copied = if has_home {
        let dest = (1..)
            .map(|n| match n {
                1 => home_base.join(FROM_REPO_DIR),
                n => home_base.join(format!("{FROM_REPO_DIR}-{n}")),
            })
            .find(|d| fs::symlink_metadata(d).is_err())
            .expect("an unused folder name");
        plan.files
            .iter()
            .try_for_each(|rel| copy_file(&base.join(rel), &dest.join(rel)))
            .map(|()| MoveOutcome::KeptForReference(dest))
            .map_err(|e| e.to_string())
    } else {
        plan.files
            .iter()
            .filter(|rel| rel.as_path() != Path::new("hooks.toml"))
            .try_for_each(|rel| copy_file(&base.join(rel), &home_base.join(rel)))
            .map_err(|e| e.to_string())
            // Last, and whole: a failure before this leaves no hooks file, so
            // the repo's scripts keep running and the move can be retried.
            .and_then(|()| {
                let file = plan.toml.clone().unwrap_or_default();
                write_hooks_toml(&home_toml, &file).map_err(|e| e.to_string())
            })
            .map(|()| MoveOutcome::Moved)
    };
    let outcome = match copied {
        Ok(outcome) => outcome,
        Err(e) => {
            return MoveReport::with(MoveOutcome::Refused(format!("couldn't copy the scripts: {e}")));
        }
    };

    let mut report = MoveReport::with(outcome);
    let mut left = BTreeSet::new();
    let mut emptied = BTreeSet::new();
    for rel in &plan.files {
        let path = Path::new(".openorchestra").join(rel);
        if tracked(runner, repo_root, &path) || fs::remove_file(base.join(rel)).is_err() {
            left.insert(rel.clone());
            report.left_in_repo.push(path);
        } else {
            emptied.extend(rel.ancestors().skip(1).map(Path::to_path_buf));
            report.removed.push(path);
        }
    }
    // Deepest first; `remove_dir` only takes an empty folder.
    for dir in emptied.iter().rev() {
        let _ = fs::remove_dir(base.join(dir));
    }
    let _ = os_compat::private_fs::write_private(&marker, files_print(&base, &left).as_bytes());
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_folders_are_from_repo_and_numbered_ones() {
        assert!(is_reference_dir("from-repo"));
        assert!(is_reference_dir("from-repo-2"));
        assert!(is_reference_dir("from-repo-17"));
        assert!(!is_reference_dir("from-repo-"));
        assert!(!is_reference_dir("from-repo-x"));
        assert!(!is_reference_dir("from-repos"));
        assert!(!is_reference_dir("scripts"));
    }

    #[test]
    fn a_repo_with_nothing_in_its_folder_has_no_legacy_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        fs::create_dir_all(repo.join(".openorchestra")).unwrap();
        assert!(!legacy_repo_hooks(&repo, &data, "repo"));
        fs::create_dir_all(repo.join(".openorchestra/scripts")).unwrap();
        assert!(legacy_repo_hooks(&repo, &data, "repo"));
        fs::create_dir_all(data.join("hooks")).unwrap();
        fs::write(local_hooks_path(&data, "repo"), "").unwrap();
        assert!(!legacy_repo_hooks(&repo, &data, "repo"));
    }
}
