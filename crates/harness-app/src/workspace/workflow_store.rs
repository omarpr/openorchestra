//! Your workflows on disk: saving one as a folder, duplicating, deleting
//! (into `factory/deleted/`) and the per-workflow drafts of unsaved edits.
// The Workflows page (the editor's next task) calls these; until then only
// the tests do.
#![cfg_attr(not(test), allow(dead_code))]

use super::factory::Origin;
use ::factory::{Blueprint, WorkflowFolder, edit};
use std::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

const YAML: &str = "blueprint.yaml";
const STAGES: &str = "stages";

/// A stable hash of a workflow folder's contents (FNV-1a over the YAML and
/// each prompt file in name order, each part framed by its length), for
/// telling whether the files changed since they were opened.
pub(crate) fn content_hash(folder: &WorkflowFolder) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for b in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    feed(folder.yaml.as_bytes());
    for (name, text) in &folder.prompts {
        feed(name.as_bytes());
        feed(text.as_bytes());
    }
    hash
}

/// The workflow in `dir`: its `blueprint.yaml` and every `stages/*.md`,
/// keyed `stages/<file>` as [`Blueprint::to_folder`] keys them.
pub(crate) fn read_folder(dir: &Path) -> io::Result<WorkflowFolder> {
    let yaml = std::fs::read_to_string(dir.join(YAML))?;
    let mut prompts = std::collections::BTreeMap::new();
    for file in prompt_files(dir)? {
        let text = std::fs::read_to_string(dir.join(STAGES).join(&file))?;
        prompts.insert(format!("{STAGES}/{file}"), text);
    }
    Ok(WorkflowFolder { yaml, prompts })
}

/// The `*.md` file names in `dir/stages`, none when it is missing.
fn prompt_files(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir.join(STAGES)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".md") && entry.file_type()?.is_file() {
            files.push(name);
        }
    }
    files.sort();
    Ok(files)
}

/// Why a workflow was not saved.
#[derive(Debug)]
pub(crate) enum SaveError {
    /// The files differ from what was opened (edited by hand, or gone).
    ChangedOnDisk,
    /// The folder does not load as a workflow; nothing was written.
    Invalid(String),
    Io(io::Error),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::ChangedOnDisk => {
                write!(f, "the workflow changed on disk since it was opened")
            }
            SaveError::Invalid(e) => write!(f, "the workflow does not load ({e})"),
            SaveError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e)
    }
}

impl From<SaveError> for io::Error {
    fn from(e: SaveError) -> Self {
        match e {
            SaveError::Io(e) => e,
            other => io::Error::other(other.to_string()),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only: stop a save right after its prompt files, as a crash would.
    static CRASH_AFTER_PROMPTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Save `folder` into `dir`: each prompt file, then the YAML, each through
/// a temp file and a rename, so a crash leaves the old YAML with its prompt
/// files; then the `stages/*.md` the folder no longer has are removed.
/// With `opened`, the files on disk must still hash to it. Returns the
/// saved folder's hash.
pub(crate) fn save_folder(
    dir: &Path,
    folder: &WorkflowFolder,
    opened: Option<u64>,
) -> Result<u64, SaveError> {
    Blueprint::from_folder(folder).map_err(|e| SaveError::Invalid(e.to_string()))?;
    let mut files = Vec::new();
    for key in folder.prompts.keys() {
        match key.strip_prefix("stages/") {
            Some(file) if file.ends_with(".md") && !file.contains(['/', '\\']) && file != ".md" => {
                files.push(file)
            }
            _ => {
                return Err(SaveError::Invalid(format!(
                    "{key} is not a stages/<stage>.md file"
                )));
            }
        }
    }
    if let Some(opened) = opened {
        match read_folder(dir) {
            Ok(current) if content_hash(&current) == opened => {}
            Ok(_) => return Err(SaveError::ChangedOnDisk),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(SaveError::ChangedOnDisk),
            Err(e) => return Err(e.into()),
        }
    }
    let stages = dir.join(STAGES);
    std::fs::create_dir_all(&stages)?;
    for (file, text) in files.iter().zip(folder.prompts.values()) {
        write_atomic(&stages.join(file), text.as_bytes())?;
    }
    #[cfg(test)]
    if CRASH_AFTER_PROMPTS.with(|c| c.get()) {
        return Err(io::Error::other("crashed after the prompts").into());
    }
    write_atomic(&dir.join(YAML), folder.yaml.as_bytes())?;
    for file in prompt_files(dir)? {
        if !folder.prompts.contains_key(&format!("{STAGES}/{file}")) {
            std::fs::remove_file(stages.join(file))?;
        }
    }
    Ok(content_hash(folder))
}

/// Write `path` through `.<name>.tmp` beside it and a rename. The temp name
/// never ends in `.md`, so a leftover is never read as a prompt.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("no file name"))?
        .to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

/// Save a copy of `bp` as a new folder in `workflows_dir`: named
/// `<name> (copy)` (or `(copy N)`) among `existing_names`, in a folder
/// named after that, clear of `existing_folders` and of folders already
/// there. Returns the folder and the copy.
pub(crate) fn duplicate(
    workflows_dir: &Path,
    bp: &Blueprint,
    existing_names: &[&str],
    existing_folders: &[&str],
) -> io::Result<(PathBuf, Blueprint)> {
    let mut copy = bp.clone();
    copy.name = edit::copy_name(&bp.name, existing_names);
    let on_disk: Vec<String> = std::fs::read_dir(workflows_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut taken: Vec<&str> = existing_folders.to_vec();
    taken.extend(on_disk.iter().map(String::as_str));
    let dir = workflows_dir.join(edit::folder_name(&copy.name, &taken));
    save_folder(&dir, &copy.to_folder(), None)?;
    Ok((dir, copy))
}

/// Move a workflow into `<data_dir>/factory/deleted/<folder>-<stamp>/`, so
/// it can be restored by hand: a folder whole, the legacy file with only
/// its `stages/`. Returns where it went. A built-in cannot be deleted.
pub(crate) fn delete(data_dir: &Path, origin: &Origin, stamp: &str) -> io::Result<PathBuf> {
    let (dir, legacy) = match origin {
        Origin::Builtin => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a built-in workflow cannot be deleted",
            ));
        }
        Origin::Folder(dir) => (dir, false),
        Origin::Legacy(dir) => (dir, true),
    };
    let folder = dir
        .file_name()
        .ok_or_else(|| io::Error::other("the workflow has no folder name"))?
        .to_string_lossy();
    let deleted = data_dir.join("factory").join("deleted");
    let target = deleted.join(format!("{folder}-{stamp}"));
    if target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    std::fs::create_dir_all(&deleted)?;
    if legacy {
        std::fs::create_dir(&target)?;
        std::fs::rename(dir.join(YAML), target.join(YAML))?;
        if dir.join(STAGES).exists() {
            std::fs::rename(dir.join(STAGES), target.join(STAGES))?;
        }
    } else {
        std::fs::rename(dir, &target)?;
    }
    Ok(target)
}

fn draft_path(data_dir: &Path, folder_key: &str) -> PathBuf {
    data_dir
        .join("factory")
        .join("drafts")
        .join(format!("{folder_key}.json"))
}

/// Keep the unsaved edits of the workflow in `folder_key` at
/// `<data_dir>/factory/drafts/<folder_key>.json`.
pub(crate) fn save_draft(
    data_dir: &Path,
    folder_key: &str,
    folder: &WorkflowFolder,
) -> io::Result<()> {
    let path = draft_path(data_dir, folder_key);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(folder).map_err(io::Error::other)?;
    write_atomic(&path, &json)
}

/// The unsaved edits kept for `folder_key`, if any (none when unreadable).
pub(crate) fn load_draft(data_dir: &Path, folder_key: &str) -> Option<WorkflowFolder> {
    let bytes = std::fs::read(draft_path(data_dir, folder_key)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Drop the unsaved edits kept for `folder_key`; none is fine.
pub(crate) fn clear_draft(data_dir: &Path, folder_key: &str) -> io::Result<()> {
    match std::fs::remove_file(draft_path(data_dir, folder_key)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Blueprint {
        Blueprint::builtin_named("Request to Ready PR").unwrap()
    }

    fn stage_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.join("stages"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn save_writes_prompts_then_yaml_and_removes_stale_prompts() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let old = ready();
        save_folder(&dir, &old.to_folder(), None).unwrap();
        assert_eq!(Blueprint::load(&dir.join("blueprint.yaml")).unwrap(), old);

        let mut new = old.clone();
        edit::rename_stage(&mut new, "self_review", "own_review").unwrap();
        new.stages.get_mut("ci_fixes").unwrap().prompt = "Fix CI, carefully.".into();

        // A crash after the prompts are written, before the YAML.
        CRASH_AFTER_PROMPTS.with(|c| c.set(true));
        let crashed = save_folder(&dir, &new.to_folder(), None);
        CRASH_AFTER_PROMPTS.with(|c| c.set(false));
        assert!(crashed.is_err());
        assert!(dir.join("stages").join("own_review.md").is_file());
        assert!(
            dir.join("stages").join("self_review.md").is_file(),
            "the old YAML's prompt file is still there"
        );
        let survived = Blueprint::load(&dir.join("blueprint.yaml")).unwrap();
        assert!(
            survived.stage("self_review").is_some(),
            "the old YAML is in place"
        );
        assert!(
            stage_files(&dir).iter().all(|f| f.ends_with(".md")),
            "no temp files left"
        );

        let hash = save_folder(&dir, &new.to_folder(), None).unwrap();
        assert_eq!(Blueprint::load(&dir.join("blueprint.yaml")).unwrap(), new);
        assert!(
            !dir.join("stages").join("self_review.md").exists(),
            "stale prompt removed"
        );
        assert_eq!(hash, content_hash(&read_folder(&dir).unwrap()));
        assert_eq!(read_folder(&dir).unwrap(), new.to_folder());
    }

    #[test]
    fn changed_on_disk_is_detected_by_hash() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let bp = ready();
        let opened = save_folder(&dir, &bp.to_folder(), None).unwrap();
        assert_eq!(opened, content_hash(&bp.to_folder()));

        // Saving over what was opened is fine, and gives the next hash.
        let mut edited = bp.clone();
        edited.stages.get_mut("ci_fixes").unwrap().prompt = "Edited.".into();
        let next = save_folder(&dir, &edited.to_folder(), Some(opened)).unwrap();
        assert_ne!(next, opened);

        // A hand edit of a prompt file is a change on disk.
        std::fs::write(dir.join("stages").join("ci_fixes.md"), "By hand.").unwrap();
        assert!(matches!(
            save_folder(&dir, &bp.to_folder(), Some(next)),
            Err(SaveError::ChangedOnDisk)
        ));
        // So is the workflow being gone.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            save_folder(&dir, &bp.to_folder(), Some(next)),
            Err(SaveError::ChangedOnDisk)
        ));
        // Without an opened hash it just writes.
        save_folder(&dir, &bp.to_folder(), None).unwrap();

        let mut a = bp.to_folder();
        let b = a.clone();
        assert_eq!(content_hash(&a), content_hash(&b));
        a.prompts.insert("stages/x.md".into(), String::new());
        assert_ne!(
            content_hash(&a),
            content_hash(&b),
            "an empty prompt file counts"
        );
    }

    #[test]
    fn a_folder_that_does_not_parse_is_not_saved() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let folder = WorkflowFolder {
            yaml: "blueprint: [not".into(),
            prompts: Default::default(),
        };
        assert!(matches!(
            save_folder(&dir, &folder, None),
            Err(SaveError::Invalid(_))
        ));
        assert!(!dir.join("blueprint.yaml").exists());
    }

    #[test]
    fn duplicate_names_the_copy_and_folder() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let bp = ready();
        let (dir, copy) = duplicate(
            &workflows,
            &bp,
            &[
                "Request to PR",
                "Request to Ready PR",
                "Request to Ready PR (copy)",
            ],
            &["request-to-ready-pr-copy-2"],
        )
        .unwrap();
        assert_eq!(copy.name, "Request to Ready PR (copy 2)");
        assert_eq!(dir, workflows.join("request-to-ready-pr-copy-2-2"));
        let loaded = Blueprint::load(&dir.join("blueprint.yaml")).unwrap();
        assert_eq!(loaded, copy);
        let mut renamed = loaded.clone();
        renamed.name = bp.name.clone();
        assert_eq!(renamed, bp, "the copy equals the original but for its name");
        let expected: Vec<String> = bp
            .to_folder()
            .prompts
            .keys()
            .map(|k| k.trim_start_matches("stages/").to_string())
            .collect();
        assert!(expected.contains(&"self_review.md".to_string()));
        assert_eq!(stage_files(&dir), expected, "every prompt is written out");

        // A folder already on disk is not reused even if the caller missed it.
        let (again, _) = duplicate(&workflows, &bp, &[], &[]).unwrap();
        assert_eq!(again, workflows.join("request-to-ready-pr-copy"));
        let (third, _) = duplicate(&workflows, &bp, &[], &[]).unwrap();
        assert_eq!(third, workflows.join("request-to-ready-pr-copy-2"));
    }

    #[test]
    fn delete_moves_into_deleted_with_a_stamp() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let dir = workflows.join("mine");
        save_folder(&dir, &ready().to_folder(), None).unwrap();
        let moved = delete(data.path(), &Origin::Folder(dir.clone()), "20261127-170000").unwrap();
        let expected = data
            .path()
            .join("factory")
            .join("deleted")
            .join("mine-20261127-170000");
        assert_eq!(moved, expected);
        assert!(!dir.exists());
        assert_eq!(
            Blueprint::load(&expected.join("blueprint.yaml")).unwrap(),
            ready()
        );

        assert!(delete(data.path(), &Origin::Builtin, "x").is_err());
    }

    #[test]
    fn delete_moves_only_the_legacy_file_and_its_stages() {
        let data = tempfile::tempdir().unwrap();
        let factory_dir = data.path().join("factory");
        save_folder(&factory_dir, &ready().to_folder(), None).unwrap();
        let other = factory_dir.join("workflows").join("other");
        save_folder(&other, &ready().to_folder(), None).unwrap();
        let moved = delete(data.path(), &Origin::Legacy(factory_dir.clone()), "s1").unwrap();
        assert_eq!(moved, factory_dir.join("deleted").join("factory-s1"));
        assert!(!factory_dir.join("blueprint.yaml").exists());
        assert!(!factory_dir.join("stages").exists());
        assert!(
            other.join("blueprint.yaml").is_file(),
            "your other workflows stay"
        );
        assert_eq!(
            Blueprint::load(&moved.join("blueprint.yaml")).unwrap(),
            ready()
        );
    }

    #[test]
    fn drafts_round_trip_and_clear() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(load_draft(data.path(), "mine"), None);
        let folder = ready().to_folder();
        save_draft(data.path(), "mine", &folder).unwrap();
        assert!(
            data.path()
                .join("factory")
                .join("drafts")
                .join("mine.json")
                .is_file()
        );
        assert_eq!(load_draft(data.path(), "mine"), Some(folder));
        assert_eq!(load_draft(data.path(), "other"), None);
        clear_draft(data.path(), "mine").unwrap();
        assert_eq!(load_draft(data.path(), "mine"), None);
        clear_draft(data.path(), "mine").unwrap();
    }
}
