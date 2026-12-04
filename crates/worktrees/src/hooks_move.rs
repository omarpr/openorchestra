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
    committed_hooks_path, load_file, local_hooks_base, local_hooks_path, print_of,
    repo_hooks_base, write_hooks_toml, HookPhase, HooksFile,
};
use crate::runner::CommandRunner;

/// Records, in the project's hooks folder, which repo copies a move left
/// behind (a print of them), so running it again changes nothing.
pub(crate) const MOVED_MARKER: &str = ".moved-from-repo";

/// Where a second move puts the repo's copies when the project already has
/// hooks of its own: `<data_dir>/hooks/<repo>/from-repo/`.
pub const FROM_REPO_DIR: &str = "from-repo";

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
    /// Entries that name a file in the project's checkout rather than in its
    /// `.openorchestra/` folder: written as absolute paths into the main
    /// checkout, so they still run from there.
    pub points_into_repo: Vec<String>,
}

impl MoveReport {
    fn with(outcome: MoveOutcome) -> Self {
        MoveReport {
            outcome,
            left_in_repo: Vec::new(),
            removed: Vec::new(),
            points_into_repo: Vec::new(),
        }
    }
}

/// Whether the project still keeps hooks in its folder that it uses: the repo
/// has `.openorchestra/hooks.toml` or `.openorchestra/scripts`, and the
/// project has no hooks file of its own (which would make them unused).
/// Only looks; reads no file contents.
pub fn legacy_repo_hooks(repo_root: &Path, data_dir: &Path, repo: &str) -> bool {
    let present = |p: PathBuf| fs::symlink_metadata(p).is_ok();
    !present(local_hooks_path(data_dir, repo))
        && (present(committed_hooks_path(repo_root))
            || present(repo_hooks_base(repo_root).join("scripts")))
}

/// What a move would take from a repo, read but not yet copied.
#[derive(Debug, Default)]
struct Plan {
    /// The repo's hooks file, if it has one.
    toml: Option<HooksFile>,
    /// Files to copy, relative to `.openorchestra/` (`hooks.toml` included).
    files: BTreeSet<PathBuf>,
    /// The repo's hooks file as it reads from the project's hooks folder.
    rewritten: HooksFile,
    points_into_repo: Vec<String>,
}

/// `path` with `.` and `..` resolved by name only (no filesystem access).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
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
    let root = normalize(repo_root);
    let mut rewrite = |entries: &[String]| -> Result<Vec<String>, String> {
        entries
            .iter()
            .map(|entry| {
                let p = Path::new(entry);
                let full = normalize(&if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
                if let Ok(rel) = full.strip_prefix(normalize(&base)) {
                    if rel.as_os_str().is_empty() {
                        return Err(format!("hooks.toml lists {entry:?}, which is not a script"));
                    }
                    no_symlink_below(&base, rel)?;
                    let target = base.join(rel);
                    if target.is_dir() {
                        return Err(format!("hooks.toml lists {entry:?}, which is a folder"));
                    }
                    if target.is_file() {
                        plan.files.insert(rel.to_path_buf());
                    }
                    // Copied to the same place under the project's hooks
                    // folder, so it resolves the same from there.
                    Ok(rel.to_string_lossy().replace('\\', "/"))
                } else if full.starts_with(&root) {
                    let abs = full.to_string_lossy().into_owned();
                    plan.points_into_repo.push(abs.clone());
                    Ok(abs)
                } else {
                    Err(format!(
                        "hooks.toml lists {entry:?}, outside the project folder; remove that entry, then move"
                    ))
                }
            })
            .collect()
    };
    let setup = rewrite(&toml.setup.scripts)?;
    let teardown = rewrite(&toml.teardown.scripts)?;
    plan.rewritten = HooksFile {
        setup: HookPhase { scripts: setup },
        teardown: HookPhase { scripts: teardown },
    };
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

/// Copy `from` to `to`, keeping its permissions (the executable bit), never
/// writing through a symlink already at `to`.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::remove_file(to)?;
    }
    fs::copy(from, to).map(|_| ())
}

/// Move a project's scripts from its folder (`<repo_root>/.openorchestra/`)
/// to the app's data folder (`<data_dir>/hooks/<repo>.toml` and
/// `<data_dir>/hooks/<repo>/`).
///
/// - With no hooks file of its own yet, the project's `hooks.toml` and its
///   scripts (those it lists under `.openorchestra/`, and everything under
///   `.openorchestra/scripts/`) are copied to the same relative places under
///   `<data_dir>/hooks/<repo>/`, executable bits kept. An entry naming a file
///   elsewhere in the checkout becomes an absolute path to it, listed in
///   [`MoveReport::points_into_repo`].
/// - With one, that one wins: the repo's are copied to
///   `<data_dir>/hooks/<repo>/from-repo/` for reference.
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
    let has_home = fs::symlink_metadata(&home_toml).is_ok();
    if has_home && fs::read_to_string(&marker).ok() == Some(files_print(&base, &plan.files)) {
        return MoveReport::with(MoveOutcome::NothingToMove);
    }

    let copied = if has_home {
        let dest = home_base.join(FROM_REPO_DIR);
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
                let file = if plan.toml.is_some() { plan.rewritten.clone() } else { HooksFile::default() };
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
    report.points_into_repo = plan.points_into_repo.clone();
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
    let _ = fs::create_dir_all(&home_base);
    let _ = fs::write(&marker, files_print(&base, &left));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_resolves_dots_by_name() {
        assert_eq!(normalize(Path::new("/r/.openorchestra/scripts/../x.sh")), PathBuf::from("/r/.openorchestra/x.sh"));
        assert_eq!(normalize(Path::new("/r/.openorchestra/./a")), PathBuf::from("/r/.openorchestra/a"));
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
