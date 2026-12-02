//! Your workflows on disk: saving one as a folder, duplicating, deleting
//! (into `factory/deleted/`) and the per-workflow drafts of unsaved edits.

use super::factory::Origin;
use ::factory::{Blueprint, WorkflowFolder, edit};
use std::fmt;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

const YAML: &str = "blueprint.yaml";
const STAGES: &str = "stages";
/// The draft key of the legacy `factory/blueprint.yaml`: dot-prefixed, so
/// no folder workflow's key (its folder name, never hidden) can equal it.
pub(crate) const LEGACY_DRAFT_KEY: &str = ".legacy-blueprint";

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
/// keyed `stages/<file>` as [`Blueprint::to_folder`] keys them. An
/// interrupted save is undone first (see [`recover`]).
pub(crate) fn read_folder(dir: &Path) -> io::Result<WorkflowFolder> {
    recover(dir)?;
    let mut budget = MAX_WORKFLOW_BYTES;
    let yaml = read_workflow_file(&dir.join(YAML), &mut budget)?;
    let files = prompt_files(dir)?;
    check_prompt_count(files.len())?;
    let mut prompts = std::collections::BTreeMap::new();
    for file in files {
        let text = read_workflow_file(&dir.join(STAGES).join(&file), &mut budget)?;
        prompts.insert(format!("{STAGES}/{file}"), text);
    }
    Ok(WorkflowFolder { yaml, prompts })
}

/// The most one workflow file may hold.
pub(crate) const MAX_WORKFLOW_FILE_BYTES: u64 = 256 * 1024;
/// The most one workflow's files may hold in all.
pub(crate) const MAX_WORKFLOW_BYTES: u64 = 2 * 1024 * 1024;
/// The most prompt files one workflow may have.
pub(crate) const MAX_PROMPT_FILES: usize = 200;

/// `Err` when a workflow has more than [`MAX_PROMPT_FILES`] prompt files.
pub(crate) fn check_prompt_count(count: usize) -> io::Result<()> {
    if count > MAX_PROMPT_FILES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the workflow has more than {MAX_PROMPT_FILES} prompt files"),
        ));
    }
    Ok(())
}

/// Read workflow file `path` as text, taking what it holds from `budget`
/// (the bytes the workflow's files may still hold in all). Only a regular
/// file: checked without following a link before it is opened, and again
/// on what was opened (never through a link, and without blocking on a
/// pipe or device), so a special file can't hang the read. At most
/// [`MAX_WORKFLOW_FILE_BYTES`] and what `budget` has left are read; past
/// either, `Err` says so.
pub(crate) fn read_workflow_file(path: &Path, budget: &mut u64) -> io::Result<String> {
    use std::io::Read as _;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let not_regular = || io::Error::new(io::ErrorKind::InvalidData, format!("{name} is not a regular file"));
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let file = open_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    let cap = MAX_WORKFLOW_FILE_BYTES.min(*budget);
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        let why = if cap < MAX_WORKFLOW_FILE_BYTES {
            format!("the workflow's files are over {} MB in all", MAX_WORKFLOW_BYTES / (1024 * 1024))
        } else {
            format!("{name} is over {} KB", MAX_WORKFLOW_FILE_BYTES / 1024)
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    *budget -= bytes.len() as u64;
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("{name} is not UTF-8 text")))
}

/// Open `path` to read, never through a link and without waiting on a
/// pipe or device.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Open `path` to read. A link was refused before (`symlink_metadata`),
/// and Windows has no FIFO in a folder to block on.
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    std::fs::File::open(path)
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
        if is_prompt_file(&entry)? {
            files.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    files.sort();
    Ok(files)
}

/// What a save sets aside, named as nobody names a file by hand: the
/// workflow being written (`.<name>.oo-saving`) and the one it replaces
/// (`.<name>.oo-old`). Recovery acts on these names only.
const SAVING: &str = "oo-saving";
const OLD: &str = "oo-old";

/// `.<name>.<what>`, a save's marker for `name`.
fn marker(name: &str, what: &str) -> String {
    format!(".{name}.{what}")
}

/// `dir`'s hidden sibling `.<folder>.<what>`.
fn sibling(dir: &Path, what: &str) -> Option<PathBuf> {
    let name = dir.file_name()?.to_string_lossy();
    Some(dir.with_file_name(marker(&name, what)))
}

/// Put back the workflow in `dir` that an interrupted save set aside: the
/// folder from `.<folder>.oo-old/` when `dir` is missing, or (the legacy
/// layout) `.blueprint.yaml.oo-old` and `.stages.oo-old/` when
/// `blueprint.yaml` is missing. Anything else is left alone.
pub(crate) fn recover(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        if let Some(old) = sibling(dir, OLD).filter(|old| old.is_dir()) {
            std::fs::rename(old, dir)?;
        }
        return Ok(());
    }
    let yaml_old = dir.join(marker(YAML, OLD));
    if !dir.join(YAML).exists() && yaml_old.is_file() {
        let stages_old = dir.join(marker(STAGES, OLD));
        if stages_old.is_dir() {
            remove_dir_if_there(&dir.join(STAGES))?;
            std::fs::rename(stages_old, dir.join(STAGES))?;
        }
        std::fs::rename(yaml_old, dir.join(YAML))?;
    }
    Ok(())
}

/// [`recover`] every folder of `workflows_dir` left aside as
/// `.<folder>.oo-old`. One beside its folder is a save's that finished but
/// for removing it: it moves to `factory/deleted/<folder>-<stamp>-old/`
/// (with `-2`, `-3`, … when taken), so it never brings back a workflow
/// deleted by hand later.
pub(crate) fn recover_all(workflows_dir: &Path, stamp: &str) -> io::Result<()> {
    let entries = match std::fs::read_dir(workflows_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let suffix = format!(".{OLD}");
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let Some(folder) = name
            .strip_prefix('.')
            .and_then(|n| n.strip_suffix(suffix.as_str()))
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        let dir = workflows_dir.join(folder);
        if !dir.exists() {
            recover(&dir)?;
            continue;
        }
        if !is_plain_token(stamp) {
            return Err(invalid(format!("‘{stamp}’ is not a plain stamp")));
        }
        let deleted = workflows_dir
            .parent()
            .ok_or_else(|| io::Error::other("the workflows folder has no parent"))?
            .join("deleted");
        let base = format!("{folder}-{stamp}-old");
        let target = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .map(|n| deleted.join(n))
            .find(|t| !t.exists())
            .expect("unbounded range");
        std::fs::create_dir_all(&deleted)?;
        std::fs::rename(workflows_dir.join(&name), target)?;
    }
    Ok(())
}

fn remove_dir_if_there(dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn remove_file_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Why a workflow was not saved.
#[derive(Debug)]
pub(crate) enum SaveError {
    /// The files differ from what was opened (edited by hand, or gone).
    ChangedOnDisk,
    /// The folder is not a workflow that can be saved; nothing was written.
    Invalid(String),
    /// The workflow's folder (or the legacy `factory/` or its `stages/`)
    /// is a link: a save would replace the link, so nothing is written.
    Link,
    Io(io::Error),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::ChangedOnDisk => {
                write!(f, "the workflow changed on disk since it was opened")
            }
            SaveError::Invalid(e) => write!(f, "the workflow cannot be saved ({e})"),
            SaveError::Link => write!(f, "This workflow's folder is a link; edit it by hand."),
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
    /// Test-only: the step at which a save stops, as a crash would.
    static CRASH_AT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Test-only: stop here when a test asked for a crash at `point`.
#[cfg(test)]
fn crash_point(point: &'static str) -> io::Result<()> {
    if CRASH_AT.with(|c| c.get()) == Some(point) {
        return Err(io::Error::other(format!("stopped at {point}")));
    }
    Ok(())
}

/// The file name of the prompt key `key` when a save can write it: a
/// `stages/<stem>.md` with a stem of `[A-Za-z0-9_-]`.
pub(crate) fn prompt_file_name(key: &str) -> Option<&str> {
    key.strip_prefix("stages/").filter(|f| {
        f.strip_suffix(".md").is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
    })
}

/// The prompt file names of `folder`, each `stages/<stem>.md` with a stem
/// of `[A-Za-z0-9_-]`, and no two equal ignoring case (macOS and Windows
/// would write them as one file).
fn prompt_file_names(folder: &WorkflowFolder) -> Result<Vec<&str>, SaveError> {
    let mut files: Vec<&str> = Vec::new();
    for key in folder.prompts.keys() {
        let file = prompt_file_name(key)
            .ok_or_else(|| SaveError::Invalid(format!("{key} is not a stages/<stage>.md file")))?;
        if let Some(twin) = files.iter().find(|f| f.eq_ignore_ascii_case(file)) {
            return Err(SaveError::Invalid(format!(
                "stages/{twin} and {key} differ only by letter case"
            )));
        }
        files.push(file);
    }
    Ok(files)
}

/// Write the YAML to `yaml` and every prompt into the new folder `stages`.
fn write_new(
    yaml: &Path,
    stages: &Path,
    folder: &WorkflowFolder,
    files: &[&str],
) -> io::Result<()> {
    std::fs::create_dir_all(stages)?;
    for (file, text) in files.iter().zip(folder.prompts.values()) {
        write_synced(&stages.join(file), text.as_bytes())?;
    }
    write_synced(yaml, folder.yaml.as_bytes())
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Whether `entry` (in `stages/`) is a prompt file: a plain `*.md` file,
/// as [`read_folder`] reads them.
fn is_prompt_file(entry: &std::fs::DirEntry) -> io::Result<bool> {
    Ok(entry.file_name().to_string_lossy().ends_with(".md") && entry.file_type()?.is_file())
}

/// Copy into the folder `to` being saved what the workflow folder `from`
/// holds beside the workflow: everything but `blueprint.yaml` and the
/// prompt files of `stages/` (a README, notes, `.git`, other files in
/// `stages/`).
fn keep_unmanaged(from: &Path, to: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == YAML {
            continue;
        }
        if name == STAGES && entry.file_type()?.is_dir() {
            keep_unmanaged_stages(&entry.path(), &to.join(STAGES))?;
        } else {
            copy_entry(&entry.path(), &to.join(&name))?;
        }
    }
    Ok(())
}

/// Copy into `to` what `stages/` folder `from` holds besides prompt files.
fn keep_unmanaged_stages(from: &Path, to: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(from) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !is_prompt_file(&entry)? {
            copy_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// Copy `from` to `to`, folders whole and links as links. A file is a
/// hard link where the disk allows one (the folder it came from goes once
/// the save is in), else a synced copy. A file never replaces one already
/// at `to`: that is one the save wrote (`Blueprint.yaml` on a disk that
/// ignores case is `blueprint.yaml`).
fn copy_entry(from: &Path, to: &Path) -> io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        let target = std::fs::read_link(from)?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, to);
        #[cfg(windows)]
        return if std::fs::metadata(from).is_ok_and(|m| m.is_dir()) {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        };
        #[cfg(not(any(unix, windows)))]
        return Err(io::Error::other(format!(
            "cannot copy the link {} to {}",
            from.display(),
            target.display()
        )));
    }
    if kind.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    match std::fs::hard_link(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(_) => {}
    }
    let mut source = std::fs::File::open(from)?;
    let mut copy = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
    {
        Ok(copy) => copy,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e),
    };
    io::copy(&mut source, &mut copy)?;
    copy.set_permissions(source.metadata()?.permissions())?;
    copy.sync_all()
}

/// What a save expects on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Nothing: the save only creates.
    Nothing,
    /// The files that hashed to this when they were opened.
    Opened(u64),
    /// Whatever is there, or nothing (Overwrite).
    Anything,
}

/// Save `bp` as the workflow of `origin` (see [`write_folder`]): with
/// `opened`, over the files that hashed to it; without, only as a new
/// one. A workflow the loader would not read back as `bp` is not written.
pub(crate) fn save_folder(
    origin: &Origin,
    bp: &Blueprint,
    opened: Option<u64>,
) -> Result<u64, SaveError> {
    save_as(origin, bp, opened.map_or(Expect::Nothing, Expect::Opened))
}

/// Save `bp` as the workflow of `origin` over whatever is there now.
pub(crate) fn overwrite_folder(origin: &Origin, bp: &Blueprint) -> Result<u64, SaveError> {
    save_as(origin, bp, Expect::Anything)
}

fn save_as(origin: &Origin, bp: &Blueprint, expect: Expect) -> Result<u64, SaveError> {
    edit::load_back(bp).map_err(|p| {
        SaveError::Invalid(match p.stage {
            Some(stage) if p.text == edit::NOT_LOADED_BACK => format!("{}: ‘{stage}’", p.text),
            _ => p.text,
        })
    })?;
    write_folder(origin, &bp.to_folder(), expect)
}

/// Write `folder` as the workflow of `origin`, so that a crash at any point
/// leaves either the old or the new version complete, each prompt file
/// matching its YAML. The whole workflow is written into a hidden sibling
/// `.<folder>.oo-saving/`, with a copy of whatever else the folder holds
/// (a README, `.git`, other files in `stages/`); the current folder is
/// renamed to `.<folder>.oo-old/`, the new one renamed into place, and the
/// old one removed. Loading puts `.oo-old` back when the folder is missing
/// ([`recover`]). The legacy `factory/blueprint.yaml` shares its folder
/// with everything else, so it swaps `blueprint.yaml` and `stages/` the
/// same way through `.blueprint.yaml.oo-saving`/`.oo-old` and
/// `.stages.oo-saving/`/`.oo-old/`, the YAML last: a missing
/// `blueprint.yaml` beside `.blueprint.yaml.oo-old` means the save did not
/// finish.
///
/// With [`Expect::Opened`], the files on disk must still hash to it, else
/// [`SaveError::ChangedOnDisk`]. With [`Expect::Nothing`] the save only
/// creates: a workflow already there (for a folder, one whose name equals
/// it ignoring case) is an `AlreadyExists` error, never overwritten. A
/// folder that does not parse, or with a prompt key that is not a plain
/// `stages/<stage>.md`, is not written, nor one whose folder (or the
/// legacy `factory/` or a `stages/`) is a link ([`SaveError::Link`]).
/// Returns the saved folder's hash.
pub(crate) fn write_folder(
    origin: &Origin,
    folder: &WorkflowFolder,
    expect: Expect,
) -> Result<u64, SaveError> {
    let (dir, legacy) = match origin {
        Origin::Builtin => {
            return Err(SaveError::Invalid(
                "a built-in workflow is never written".to_string(),
            ));
        }
        Origin::Folder(dir) => (dir, false),
        Origin::Legacy(dir) => (dir, true),
    };
    Blueprint::from_folder(folder).map_err(|e| SaveError::Invalid(e.to_string()))?;
    let files = prompt_file_names(folder)?;
    if is_link(dir) || is_link(&dir.join(STAGES)) {
        return Err(SaveError::Link);
    }
    recover(dir)?;
    match expect {
        Expect::Nothing if workflow_exists(dir, legacy)? => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("a workflow is already saved at {}", dir.display()),
            )
            .into());
        }
        Expect::Opened(opened) => match read_folder(dir) {
            Ok(current) if content_hash(&current) == opened => {}
            Ok(_) => return Err(SaveError::ChangedOnDisk),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(SaveError::ChangedOnDisk);
            }
            Err(e) => return Err(e.into()),
        },
        _ => {}
    }
    if legacy {
        save_legacy(dir, folder, &files)?;
    } else {
        save_swapped(dir, folder, &files)?;
    }
    Ok(content_hash(folder))
}

/// Whether a workflow is saved at `dir`: the legacy `blueprint.yaml`, or a
/// folder whose name equals `dir`'s ignoring ASCII case.
fn workflow_exists(dir: &Path, legacy: bool) -> io::Result<bool> {
    if legacy {
        return Ok(dir.join(YAML).exists());
    }
    if dir.exists() {
        return Ok(true);
    }
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Ok(false);
    };
    let name = name.to_string_lossy();
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for entry in entries {
        if entry?
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(&name)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn save_swapped(dir: &Path, folder: &WorkflowFolder, files: &[&str]) -> io::Result<()> {
    let no_name = || io::Error::other("the workflow has no folder name");
    let saving = sibling(dir, SAVING).ok_or_else(no_name)?;
    let old = sibling(dir, OLD).ok_or_else(no_name)?;
    // `recover` ran: an `.oo-old` beside the folder is a finished save's.
    remove_dir_if_there(&saving)?;
    remove_dir_if_there(&old)?;
    write_new(&saving.join(YAML), &saving.join(STAGES), folder, files)?;
    if dir.exists() {
        keep_unmanaged(dir, &saving)?;
    }
    #[cfg(test)]
    crash_point("saving")?;
    if dir.exists() {
        std::fs::rename(dir, &old)?;
    }
    #[cfg(test)]
    crash_point("old")?;
    std::fs::rename(&saving, dir)?;
    remove_dir_if_there(&old)
}

fn save_legacy(dir: &Path, folder: &WorkflowFolder, files: &[&str]) -> io::Result<()> {
    let (yaml, stages) = (dir.join(YAML), dir.join(STAGES));
    let (yaml_saving, stages_saving) = (
        dir.join(marker(YAML, SAVING)),
        dir.join(marker(STAGES, SAVING)),
    );
    let (yaml_old, stages_old) = (dir.join(marker(YAML, OLD)), dir.join(marker(STAGES, OLD)));
    // `recover` ran: any `.oo-old` is a finished save's.
    remove_file_if_there(&yaml_saving)?;
    remove_dir_if_there(&stages_saving)?;
    remove_file_if_there(&yaml_old)?;
    remove_dir_if_there(&stages_old)?;
    write_new(&yaml_saving, &stages_saving, folder, files)?;
    keep_unmanaged_stages(&stages, &stages_saving)?;
    #[cfg(test)]
    crash_point("saving")?;
    if yaml.exists() {
        std::fs::rename(&yaml, &yaml_old)?;
    }
    #[cfg(test)]
    crash_point("yaml-old")?;
    // An empty `.stages.oo-old/` stands for "there were none", so that
    // undoing the save removes the new ones.
    if stages.exists() {
        std::fs::rename(&stages, &stages_old)?;
    } else {
        std::fs::create_dir(&stages_old)?;
    }
    #[cfg(test)]
    crash_point("old")?;
    std::fs::rename(&stages_saving, &stages)?;
    #[cfg(test)]
    crash_point("stages")?;
    std::fs::rename(&yaml_saving, &yaml)?;
    remove_file_if_there(&yaml_old)?;
    remove_dir_if_there(&stages_old)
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
    // Folder names come out lowercase, and macOS and Windows file names
    // ignore case: `Foo` on disk takes `foo`.
    let lowered: Vec<String> = existing_folders
        .iter()
        .map(|f| f.to_ascii_lowercase())
        .chain(on_disk.iter().map(|f| f.to_ascii_lowercase()))
        .collect();
    let taken: Vec<&str> = lowered.iter().map(String::as_str).collect();
    let dir = workflows_dir.join(edit::folder_name(&copy.name, &taken));
    save_folder(&Origin::Folder(dir.clone()), &copy, None)?;
    Ok((dir, copy))
}

/// A draft key or delete stamp: `[A-Za-z0-9_.-]+` without `..`.
fn is_plain_token(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

/// Move a workflow into `<data_dir>/factory/deleted/<folder>-<stamp>/`, so
/// it can be restored by hand: a folder of `factory/workflows/` whole, the
/// legacy `factory/blueprint.yaml` with only its `stages/`. What an
/// interrupted save left beside it goes too, so loading never brings it
/// back. Returns where it went. A built-in, a path outside your workflows
/// and a stamp outside `[A-Za-z0-9_.-]` (or with `..`) are refused.
pub(crate) fn delete(data_dir: &Path, origin: &Origin, stamp: &str) -> io::Result<PathBuf> {
    let factory_dir = data_dir.join("factory");
    let plain = |p: &Path| !p.components().any(|c| c == Component::ParentDir);
    let (dir, legacy) = match origin {
        Origin::Builtin => return Err(invalid("a built-in workflow cannot be deleted".into())),
        Origin::Folder(dir)
            if plain(dir) && dir.parent() == Some(factory_dir.join("workflows").as_path()) =>
        {
            (dir, false)
        }
        Origin::Legacy(dir) if *dir == factory_dir => (dir, true),
        Origin::Folder(dir) | Origin::Legacy(dir) => {
            return Err(invalid(format!(
                "{} is not one of your workflows",
                dir.display()
            )));
        }
    };
    if !is_plain_token(stamp) {
        return Err(invalid(format!("‘{stamp}’ is not a plain stamp")));
    }
    let folder = dir
        .file_name()
        .ok_or_else(|| io::Error::other("the workflow has no folder name"))?
        .to_string_lossy();
    let deleted = factory_dir.join("deleted");
    let target = deleted.join(format!("{folder}-{stamp}"));
    if target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    recover(dir)?;
    std::fs::create_dir_all(&deleted)?;
    if legacy {
        std::fs::create_dir(&target)?;
        std::fs::rename(dir.join(YAML), target.join(YAML))?;
        if dir.join(STAGES).exists() {
            std::fs::rename(dir.join(STAGES), target.join(STAGES))?;
        }
        for what in [OLD, SAVING] {
            remove_file_if_there(&dir.join(marker(YAML, what)))?;
            remove_dir_if_there(&dir.join(marker(STAGES, what)))?;
        }
    } else {
        std::fs::rename(dir, &target)?;
        for what in [OLD, SAVING] {
            if let Some(leftover) = sibling(dir, what) {
                remove_dir_if_there(&leftover)?;
            }
        }
    }
    Ok(target)
}

/// The draft key of a workflow: its folder name, [`LEGACY_DRAFT_KEY`] for
/// the legacy file; a built-in has none. A folder named outside
/// `[A-Za-z0-9_.-]` (by hand) gets `x-<hash of its name>` instead, which is
/// plain and the same every time.
pub(crate) fn draft_key(origin: &Origin) -> Option<String> {
    match origin {
        Origin::Builtin => None,
        Origin::Folder(dir) => {
            let name = dir.file_name()?.to_string_lossy().into_owned();
            Some(if is_plain_token(&name) {
                name
            } else {
                format!("x-{:016x}", fnv1a(name.as_bytes()))
            })
        }
        Origin::Legacy(_) => Some(LEGACY_DRAFT_KEY.to_string()),
    }
}

/// 64-bit FNV-1a of `bytes`: stable across builds and platforms.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A workflow's unsaved edits: the workflow as it is being edited, kept
/// as it is (it need not load: no parser reads it back), and the hash of
/// the files it was based on, for telling a hand edit made since. `None`
/// when those files could not be read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Draft {
    /// Defaults, as a stage's optional keys do, so a draft written before
    /// a key was added still reads.
    #[serde(default)]
    pub base_hash: Option<u64>,
    /// Each stage's prompt text is in its stage.
    pub blueprint: Blueprint,
}

/// `<data_dir>/factory/drafts/<folder_key>.json`, for a plain key.
fn draft_path(data_dir: &Path, folder_key: &str) -> io::Result<PathBuf> {
    if !is_plain_token(folder_key) {
        return Err(invalid(format!("‘{folder_key}’ is not a plain draft key")));
    }
    Ok(data_dir
        .join("factory")
        .join("drafts")
        .join(format!("{folder_key}.json")))
}

/// Keep the unsaved edits of the workflow in `folder_key` at
/// `<data_dir>/factory/drafts/<folder_key>.json`, through a temp file and
/// a rename.
pub(crate) fn save_draft(data_dir: &Path, folder_key: &str, draft: &Draft) -> io::Result<()> {
    let path = draft_path(data_dir, folder_key)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(draft).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    write_synced(&tmp, &json)?;
    std::fs::rename(&tmp, &path)
}

/// The unsaved edits kept for `folder_key`, if any (none when unreadable,
/// or in the old form of the workflow's files).
pub(crate) fn load_draft(data_dir: &Path, folder_key: &str) -> Option<Draft> {
    let bytes = std::fs::read(draft_path(data_dir, folder_key).ok()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Drop the unsaved edits kept for `folder_key`; none is fine.
pub(crate) fn clear_draft(data_dir: &Path, folder_key: &str) -> io::Result<()> {
    remove_file_if_there(&draft_path(data_dir, folder_key)?)
}

#[cfg(test)]
mod tests {
    use super::super::factory::load_workflows;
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

    /// Request to Ready PR with a stage renamed and a prompt changed.
    fn edited() -> Blueprint {
        let mut new = ready();
        edit::rename_stage(&mut new, "self_review", "own_review").unwrap();
        new.stages.get_mut("ci_fixes").unwrap().prompt = "Fix CI, carefully.".into();
        new
    }

    fn crash_at(point: &'static str, save: impl FnOnce() -> Result<u64, SaveError>) {
        CRASH_AT.with(|c| c.set(Some(point)));
        let saved = save();
        CRASH_AT.with(|c| c.set(None));
        match saved {
            Err(SaveError::Io(e)) => assert_eq!(e.to_string(), format!("stopped at {point}")),
            other => panic!("the save should stop at {point}: {other:?}"),
        }
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The one user workflow `load_workflows` lists.
    fn listed(data_dir: &Path) -> Blueprint {
        let sources = load_workflows(data_dir);
        let mut user = sources.iter().filter(|s| s.origin != Origin::Builtin);
        let only = user.next().expect("a user workflow is listed");
        assert!(user.next().is_none(), "one user workflow");
        only.workflow.clone().unwrap()
    }

    #[test]
    fn save_swaps_in_the_whole_folder_and_drops_stale_prompts() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let origin = Origin::Folder(dir.clone());
        let old = ready();
        save_folder(&origin, &old, None).unwrap();
        assert_eq!(Blueprint::load(&dir.join("blueprint.yaml")).unwrap(), old);
        assert_eq!(read_folder(&dir).unwrap(), old.to_folder());

        let new = edited();
        let hash = save_folder(
            &origin,
            &new,
            Some(content_hash(&old.to_folder())),
        )
        .unwrap();
        assert_eq!(names_in(data.path()), ["mine"], "no .saving or .old left");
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
        let origin = Origin::Folder(dir.clone());
        let bp = ready();
        let opened = save_folder(&origin, &bp, None).unwrap();
        assert_eq!(opened, content_hash(&bp.to_folder()));

        // Saving over what was opened is fine, and gives the next hash.
        let mut edited = bp.clone();
        edited.stages.get_mut("ci_fixes").unwrap().prompt = "Edited.".into();
        let next = save_folder(&origin, &edited, Some(opened)).unwrap();
        assert_ne!(next, opened);

        // A hand edit of a prompt file is a change on disk.
        std::fs::write(dir.join("stages").join("ci_fixes.md"), "By hand.").unwrap();
        assert!(matches!(
            save_folder(&origin, &bp, Some(next)),
            Err(SaveError::ChangedOnDisk)
        ));
        // So is the workflow being gone.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            save_folder(&origin, &bp, Some(next)),
            Err(SaveError::ChangedOnDisk)
        ));
        // Without an opened hash it just writes.
        save_folder(&origin, &bp, None).unwrap();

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
            write_folder(&Origin::Folder(dir.clone()), &folder, Expect::Nothing),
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
    fn duplicate_never_reuses_a_folder_that_differs_only_by_case() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let by_hand = workflows.join("Request-To-Ready-PR-Copy");
        let theirs = Blueprint::builtin_named("Request to PR").unwrap();
        save_folder(&Origin::Folder(by_hand.clone()), &theirs, None).unwrap();
        let (dir, _) =
            duplicate(&workflows, &ready(), &[], &["Request-To-Ready-PR-Copy-2"]).unwrap();
        assert_eq!(dir, workflows.join("request-to-ready-pr-copy-3"));
        assert_eq!(
            read_folder(&by_hand).unwrap(),
            theirs.to_folder(),
            "left alone"
        );
    }

    #[test]
    fn a_save_without_an_opened_hash_only_creates() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let mine = Origin::Folder(workflows.join("mine"));
        save_folder(&mine, &ready(), None).unwrap();
        let refused = save_folder(&mine, &edited(), None);
        assert!(
            matches!(&refused, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists),
            "{refused:?}"
        );
        assert_eq!(
            read_folder(&workflows.join("mine")).unwrap(),
            ready().to_folder()
        );

        // A folder of the same name but for its case counts as there.
        let by_hand = workflows.join("Theirs");
        save_folder(&Origin::Folder(by_hand.clone()), &ready(), None).unwrap();
        let theirs = Origin::Folder(workflows.join("theirs"));
        assert!(save_folder(&theirs, &edited(), None).is_err());
        assert_eq!(read_folder(&by_hand).unwrap(), ready().to_folder());

        let factory_dir = data.path().join("factory");
        let legacy = Origin::Legacy(factory_dir.clone());
        save_folder(&legacy, &ready(), None).unwrap();
        assert!(save_folder(&legacy, &edited(), None).is_err());
        assert_eq!(read_folder(&factory_dir).unwrap(), ready().to_folder());
    }

    #[test]
    fn delete_moves_into_deleted_with_a_stamp() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let dir = workflows.join("mine");
        save_folder(&Origin::Folder(dir.clone()), &ready(), None).unwrap();
        // A copy left aside by an interrupted save is not brought back later.
        std::fs::create_dir_all(workflows.join(".mine.oo-old").join("stages")).unwrap();
        std::fs::copy(
            dir.join("blueprint.yaml"),
            workflows.join(".mine.oo-old/blueprint.yaml"),
        )
        .unwrap();
        // One made by hand is not a save's: it stays.
        std::fs::create_dir_all(workflows.join(".mine.old")).unwrap();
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
        assert!(!workflows.join(".mine.oo-old").exists());
        assert!(workflows.join(".mine.old").is_dir(), "left alone");
        assert!(
            load_workflows(data.path())
                .iter()
                .all(|s| s.origin == Origin::Builtin)
        );

        assert!(delete(data.path(), &Origin::Builtin, "x").is_err());
    }

    #[test]
    fn delete_moves_only_the_legacy_file_and_its_stages() {
        let data = tempfile::tempdir().unwrap();
        let factory_dir = data.path().join("factory");
        let legacy = Origin::Legacy(factory_dir.clone());
        save_folder(&legacy, &ready(), None).unwrap();
        std::fs::write(factory_dir.join(".blueprint.yaml.oo-old"), "stale").unwrap();
        std::fs::write(factory_dir.join("blueprint.yaml.old"), "by hand").unwrap();
        let other = factory_dir.join("workflows").join("other");
        save_folder(&Origin::Folder(other.clone()), &ready(), None).unwrap();
        let moved = delete(data.path(), &legacy, "s1").unwrap();
        assert_eq!(moved, factory_dir.join("deleted").join("factory-s1"));
        assert!(!factory_dir.join("blueprint.yaml").exists());
        assert!(!factory_dir.join("stages").exists());
        assert!(
            !factory_dir.join(".blueprint.yaml.oo-old").exists(),
            "nothing to bring back"
        );
        assert!(factory_dir.join("blueprint.yaml.old").is_file(), "left alone");
        assert!(
            other.join("blueprint.yaml").is_file(),
            "your other workflows stay"
        );
        assert_eq!(
            Blueprint::load(&moved.join("blueprint.yaml")).unwrap(),
            ready()
        );
    }

    fn draft_of(bp: Blueprint) -> Draft {
        Draft {
            base_hash: Some(7),
            blueprint: bp,
        }
    }

    #[test]
    fn a_draft_keeps_a_workflow_that_would_not_load() {
        let data = tempfile::tempdir().unwrap();
        let mut bp = ready();
        bp.name = String::new();
        bp.stages.get_mut("triage").unwrap().to.clear();
        bp.stages.get_mut("create_pr").unwrap().to.push(::factory::Route {
            stage: "ghost".into(),
            when: None,
        });
        assert!(Blueprint::from_folder(&bp.to_folder()).is_err());
        let draft = Draft {
            base_hash: Some(u64::MAX),
            blueprint: bp,
        };
        save_draft(data.path(), "mine", &draft).unwrap();
        assert_eq!(load_draft(data.path(), "mine"), Some(draft));
        // No base: a workflow whose files could not be read.
        let draft = Draft {
            base_hash: None,
            blueprint: ready(),
        };
        save_draft(data.path(), "mine", &draft).unwrap();
        assert_eq!(load_draft(data.path(), "mine"), Some(draft));
        // A draft in the old form (the workflow's files) is ignored.
        let path = data.path().join("factory").join("drafts").join("mine.json");
        std::fs::write(&path, serde_json::to_vec(&ready().to_folder()).unwrap()).unwrap();
        assert_eq!(load_draft(data.path(), "mine"), None);
    }

    #[test]
    fn a_folder_with_an_odd_name_gets_a_plain_draft_key() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("factory").join("workflows");
        let key = |name: &str| draft_key(&Origin::Folder(root.join(name))).unwrap();
        assert_eq!(key("my-flow_2.x"), "my-flow_2.x");
        let odd = key("My Flow");
        assert!(odd.starts_with("x-"), "{odd}");
        assert_eq!(odd.len(), 2 + 16, "{odd}");
        assert_eq!(odd, key("My Flow"), "stable");
        assert_ne!(odd, key("My  Flow"));
        assert_ne!(key("café"), key("cafe"));
        assert_ne!(key("a..b"), "a..b");
        // A key that works.
        save_draft(data.path(), &odd, &draft_of(ready())).unwrap();
        assert_eq!(load_draft(data.path(), &odd), Some(draft_of(ready())));
    }

    #[test]
    fn drafts_round_trip_and_clear() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(load_draft(data.path(), "mine"), None);
        let folder = draft_of(ready());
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

        assert_eq!(draft_key(&Origin::Builtin), None);
        assert_eq!(
            draft_key(&Origin::Folder(data.path().join("mine"))).as_deref(),
            Some("mine")
        );
        assert_eq!(
            draft_key(&Origin::Legacy(data.path().join("factory"))).as_deref(),
            Some(".legacy-blueprint")
        );
        // The legacy key is a plain one: its draft keeps and comes back.
        let folder = draft_of(ready());
        save_draft(data.path(), LEGACY_DRAFT_KEY, &folder).unwrap();
        assert_eq!(load_draft(data.path(), LEGACY_DRAFT_KEY), Some(folder));
        assert_eq!(load_draft(data.path(), "legacy-blueprint"), None);
    }

    #[test]
    fn an_interrupted_save_leaves_the_old_workflow_complete() {
        for point in ["saving", "old"] {
            let data = tempfile::tempdir().unwrap();
            let workflows = data.path().join("factory").join("workflows");
            let dir = workflows.join("mine");
            let origin = Origin::Folder(dir.clone());
            let opened = save_folder(&origin, &ready(), None).unwrap();
            crash_at(point, || {
                save_folder(&origin, &edited(), Some(opened))
            });

            assert_eq!(listed(data.path()), ready(), "after a stop at {point}");
            assert_eq!(read_folder(&dir).unwrap(), ready().to_folder(), "{point}");

            let hash = save_folder(
                &origin,
                &edited(),
                Some(content_hash(&ready().to_folder())),
            )
            .unwrap();
            assert_eq!(read_folder(&dir).unwrap(), edited().to_folder(), "{point}");
            assert_eq!(hash, content_hash(&edited().to_folder()));
            assert_eq!(
                names_in(&workflows),
                ["mine"],
                "leftovers cleared after {point}"
            );
        }
    }

    /// `read_folder(dir)` on another thread: `None` when it has not
    /// returned in 5 s (it blocked).
    fn read_folder_in_time(dir: &Path) -> Option<Result<WorkflowFolder, String>> {
        let dir = dir.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_folder(&dir).map_err(|e| e.to_string()));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_for_a_workflow_file_is_refused_without_blocking() {
        use std::os::unix::ffi::OsStrExt as _;
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("blueprint.yaml");
        let c = std::ffi::CString::new(yaml.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path for the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let read = read_folder_in_time(&dir).expect("the read blocked on a FIFO");
        let err = read.unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn an_oversized_workflow_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let origin = Origin::Folder(dir.clone());
        save_folder(&origin, &ready(), None).unwrap();
        // One prompt file over 256 KB.
        let big = dir.join("stages").join("big.md");
        std::fs::write(&big, "x".repeat(256 * 1024 + 1)).unwrap();
        let err = read_folder_in_time(&dir).unwrap().unwrap_err();
        assert!(err.contains("big.md is over 256 KB"), "{err}");
        // Each under the cap, over 2 MB in all.
        std::fs::remove_file(&big).unwrap();
        for i in 0..9 {
            std::fs::write(dir.join("stages").join(format!("p{i}.md")), "y".repeat(250 * 1024)).unwrap();
        }
        let err = read_folder_in_time(&dir).unwrap().unwrap_err();
        assert!(err.contains("over 2 MB in all"), "{err}");
        // Too many prompt files, each tiny.
        for i in 0..9 {
            std::fs::remove_file(dir.join("stages").join(format!("p{i}.md"))).unwrap();
        }
        for i in 0..=MAX_PROMPT_FILES {
            std::fs::write(dir.join("stages").join(format!("n{i}.md")), "z").unwrap();
        }
        let err = read_folder_in_time(&dir).unwrap().unwrap_err();
        assert!(err.contains("more than 200 prompt files"), "{err}");
    }

    #[test]
    fn read_folder_brings_back_a_folder_left_aside() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let dir = workflows.join("mine");
        let origin = Origin::Folder(dir.clone());
        let opened = save_folder(&origin, &ready(), None).unwrap();
        crash_at("old", || {
            save_folder(&origin, &edited(), Some(opened))
        });
        assert!(!dir.exists());
        assert_eq!(read_folder(&dir).unwrap(), ready().to_folder());
    }

    #[test]
    fn an_interrupted_legacy_save_leaves_the_old_workflow_complete() {
        for point in ["saving", "yaml-old", "old", "stages"] {
            let data = tempfile::tempdir().unwrap();
            let factory_dir = data.path().join("factory");
            let legacy = Origin::Legacy(factory_dir.clone());
            let opened = save_folder(&legacy, &ready(), None).unwrap();
            crash_at(point, || {
                save_folder(&legacy, &edited(), Some(opened))
            });

            assert_eq!(listed(data.path()), ready(), "after a stop at {point}");
            assert_eq!(
                read_folder(&factory_dir).unwrap(),
                ready().to_folder(),
                "{point}"
            );

            save_folder(
                &legacy,
                &edited(),
                Some(content_hash(&ready().to_folder())),
            )
            .unwrap();
            assert_eq!(listed(data.path()), edited(), "{point}");
            assert_eq!(
                read_folder(&factory_dir).unwrap(),
                edited().to_folder(),
                "{point}"
            );
            assert_eq!(
                names_in(&factory_dir),
                ["blueprint.yaml", "stages"],
                "{point}"
            );
        }
    }

    /// Files a person keeps in a workflow folder beside the workflow.
    fn plant_own_files(dir: &Path) {
        std::fs::write(dir.join("README.md"), "Read me.").unwrap();
        std::fs::create_dir_all(dir.join(".git").join("refs")).unwrap();
        std::fs::write(dir.join(".git").join("HEAD"), "ref: main").unwrap();
        std::fs::write(dir.join("stages").join("notes.txt"), "Notes.").unwrap();
        std::fs::create_dir_all(dir.join("stages").join("drafts")).unwrap();
        std::fs::write(dir.join("stages").join("drafts").join("x.md"), "Old idea.").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("README.md", dir.join("readme-link")).unwrap();
    }

    fn assert_own_files_kept(dir: &Path) {
        let read = |p: &str| std::fs::read_to_string(dir.join(p)).unwrap();
        assert_eq!(read("README.md"), "Read me.");
        assert_eq!(read(".git/HEAD"), "ref: main");
        assert!(dir.join(".git").join("refs").is_dir());
        assert_eq!(read("stages/notes.txt"), "Notes.");
        assert_eq!(read("stages/drafts/x.md"), "Old idea.");
        #[cfg(unix)]
        assert_eq!(
            std::fs::read_link(dir.join("readme-link")).unwrap(),
            Path::new("README.md")
        );
    }

    #[test]
    fn a_save_keeps_what_the_editor_does_not_manage() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let dir = workflows.join("mine");
        let origin = Origin::Folder(dir.clone());
        save_folder(&origin, &ready(), None).unwrap();
        plant_own_files(&dir);
        let opened = content_hash(&read_folder(&dir).unwrap());
        assert_eq!(opened, content_hash(&ready().to_folder()), "not the workflow's");
        save_folder(&origin, &edited(), Some(opened)).unwrap();
        assert_own_files_kept(&dir);
        assert_eq!(read_folder(&dir).unwrap(), edited().to_folder());
        assert!(!dir.join("stages").join("self_review.md").exists(), "stale prompt");
        assert_eq!(names_in(&workflows), ["mine"]);

        // The legacy file's `stages/` too (the rest of `factory/` is never
        // touched).
        let factory_dir = data.path().join("factory");
        let legacy = Origin::Legacy(factory_dir.clone());
        save_folder(&legacy, &ready(), None).unwrap();
        std::fs::write(factory_dir.join("stages").join("notes.txt"), "Notes.").unwrap();
        std::fs::write(factory_dir.join("README.md"), "Mine.").unwrap();
        save_folder(&legacy, &edited(), Some(opened)).unwrap();
        let read = |p: &str| std::fs::read_to_string(factory_dir.join(p)).unwrap();
        assert_eq!(read("stages/notes.txt"), "Notes.");
        assert_eq!(read("README.md"), "Mine.");
        assert_eq!(read_folder(&factory_dir).unwrap(), edited().to_folder());
    }

    #[test]
    fn keeping_a_file_never_overwrites_what_the_save_wrote() {
        let data = tempfile::tempdir().unwrap();
        let (from, to) = (data.path().join("Blueprint.yaml"), data.path().join("new.yaml"));
        std::fs::write(&from, "by hand").unwrap();
        std::fs::write(&to, "saved").unwrap();
        copy_entry(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "saved");
        let fresh = data.path().join("fresh.yaml");
        copy_entry(&from, &fresh).unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "by hand");
    }

    #[test]
    #[cfg(unix)]
    fn a_linked_folder_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("real");
        save_folder(&Origin::Folder(real.clone()), &ready(), None).unwrap();
        let workflows = data.path().join("factory").join("workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        let link = workflows.join("mine");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let opened = content_hash(&read_folder(&link).unwrap());
        for expect in [Some(opened), None] {
            let refused = save_folder(&Origin::Folder(link.clone()), &edited(), expect);
            assert!(matches!(refused, Err(SaveError::Link)), "{refused:?}");
        }
        assert_eq!(
            SaveError::Link.to_string(),
            "This workflow's folder is a link; edit it by hand."
        );
        let refused = overwrite_folder(&Origin::Folder(link.clone()), &edited());
        assert!(matches!(refused, Err(SaveError::Link)), "{refused:?}");
        assert!(is_link(&link), "the link stays");
        assert_eq!(read_folder(&real).unwrap(), ready().to_folder(), "untouched");
        assert_eq!(names_in(&workflows), ["mine"]);

        // A folder whose `stages/` is a link, and the legacy file's.
        let factory_dir = data.path().join("factory");
        let legacy = Origin::Legacy(factory_dir.clone());
        save_folder(&legacy, &ready(), None).unwrap();
        let opened = content_hash(&read_folder(&factory_dir).unwrap());
        std::fs::rename(factory_dir.join("stages"), elsewhere.path().join("stages")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("stages"), factory_dir.join("stages"))
            .unwrap();
        let refused = save_folder(&legacy, &edited(), Some(opened));
        assert!(matches!(refused, Err(SaveError::Link)), "{refused:?}");
        assert!(is_link(&factory_dir.join("stages")));
        // The legacy `factory/` itself a link.
        let linked_factory = data.path().join("linked");
        std::os::unix::fs::symlink(&factory_dir, &linked_factory).unwrap();
        let refused = overwrite_folder(&Origin::Legacy(linked_factory), &edited());
        assert!(matches!(refused, Err(SaveError::Link)), "{refused:?}");
    }

    #[test]
    fn names_a_person_could_make_are_never_recovered() {
        let data = tempfile::tempdir().unwrap();
        let factory_dir = data.path().join("factory");
        let workflows = factory_dir.join("workflows");
        // As by hand: the old marker names, beside no workflow.
        std::fs::create_dir_all(factory_dir.join("stages.old")).unwrap();
        std::fs::write(factory_dir.join("blueprint.yaml.old"), ready().to_yaml()).unwrap();
        std::fs::create_dir_all(workflows.join(".mine.old")).unwrap();
        std::fs::write(workflows.join(".mine.old").join("blueprint.yaml"), ready().to_yaml())
            .unwrap();
        assert!(
            load_workflows(data.path())
                .iter()
                .all(|s| s.origin == Origin::Builtin)
        );
        assert_eq!(
            names_in(&factory_dir),
            ["blueprint.yaml.old", "stages.old", "workflows"]
        );
        assert_eq!(names_in(&workflows), [".mine.old"]);

        // A save's own markers still come back.
        std::fs::create_dir_all(factory_dir.join(".stages.oo-old")).unwrap();
        std::fs::write(factory_dir.join(".blueprint.yaml.oo-old"), ready().to_yaml()).unwrap();
        std::fs::create_dir_all(workflows.join(".mine.oo-old")).unwrap();
        std::fs::write(workflows.join(".mine.oo-old").join("blueprint.yaml"), ready().to_yaml())
            .unwrap();
        let listed: Vec<Origin> = load_workflows(data.path())
            .into_iter()
            .filter(|s| s.origin != Origin::Builtin)
            .map(|s| s.origin)
            .collect();
        assert_eq!(
            listed,
            [
                Origin::Folder(workflows.join("mine")),
                Origin::Legacy(factory_dir.clone())
            ]
        );
    }

    #[test]
    fn a_finished_saves_leftover_goes_to_deleted() {
        let data = tempfile::tempdir().unwrap();
        let factory_dir = data.path().join("factory");
        let workflows = factory_dir.join("workflows");
        let dir = workflows.join("mine");
        save_folder(&Origin::Folder(dir.clone()), &edited(), None).unwrap();
        // A save that finished but for removing the old copy.
        let leftover = || {
            let old = workflows.join(".mine.oo-old");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("blueprint.yaml"), ready().to_yaml()).unwrap();
        };
        leftover();
        recover_all(&workflows, "s1").unwrap();
        assert_eq!(names_in(&workflows), ["mine"]);
        let kept = factory_dir.join("deleted").join("mine-s1-old");
        assert_eq!(Blueprint::load(&kept.join("blueprint.yaml")).unwrap(), ready());
        assert_eq!(read_folder(&dir).unwrap(), edited().to_folder(), "untouched");
        leftover();
        recover_all(&workflows, "s1").unwrap();
        assert!(factory_dir.join("deleted").join("mine-s1-old-2").is_dir());
        assert!(recover_all(&workflows, "../x").is_ok(), "nothing to move");

        // Deleted by hand later, it is not brought back.
        leftover();
        load_workflows(data.path());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            load_workflows(data.path())
                .iter()
                .all(|s| s.origin == Origin::Builtin)
        );
        assert_eq!(names_in(&workflows), Vec::<String>::new());
    }

    #[test]
    fn a_save_that_would_not_load_back_as_edited_writes_nothing() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let mut bp = ready();
        bp.stages.get_mut("triage").unwrap().outputs[0].description = "one\ntwo: three".into();
        let refused = save_folder(&Origin::Folder(dir.clone()), &bp, None);
        match &refused {
            Err(SaveError::Invalid(e)) => {
                assert_eq!(e, &format!("{}: ‘triage’", edit::NOT_LOADED_BACK));
            }
            other => panic!("{other:?}"),
        }
        assert!(!dir.exists());
        // What the file form only tidies saves.
        let mut bp = ready();
        bp.stages.get_mut("triage").unwrap().about = Some("Sorts it. ".into());
        save_folder(&Origin::Folder(dir.clone()), &bp, None).unwrap();
    }

    #[test]
    fn a_draft_without_a_key_added_since_still_loads() {
        let data = tempfile::tempdir().unwrap();
        let mut json = serde_json::to_value(draft_of(ready())).unwrap();
        json.as_object_mut().unwrap().remove("base_hash");
        json["blueprint"]["stages"]["triage"]
            .as_object_mut()
            .unwrap()
            .remove("about");
        let path = data.path().join("factory").join("drafts").join("mine.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let draft = load_draft(data.path(), "mine").expect("it loads");
        assert_eq!(draft.base_hash, None);
        assert_eq!(draft.blueprint.stage("triage").unwrap().about, None);
        assert_eq!(draft.blueprint.stage("spec"), ready().stage("spec"));
    }

    #[test]
    fn hidden_folders_are_not_listed() {
        let data = tempfile::tempdir().unwrap();
        let workflows = data.path().join("factory").join("workflows");
        let hidden = Origin::Folder(workflows.join(".mine.oo-saving"));
        save_folder(&hidden, &ready(), None).unwrap();
        assert!(
            load_workflows(data.path())
                .iter()
                .all(|s| s.origin == Origin::Builtin)
        );
    }

    #[test]
    fn a_case_only_stage_rename_saves_and_still_loads() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let origin = Origin::Folder(dir.clone());
        let opened = save_folder(&origin, &ready(), None).unwrap();
        let mut new = ready();
        edit::rename_stage(&mut new, "self_review", "Self_review").unwrap();
        save_folder(&origin, &new, Some(opened)).unwrap();
        assert_eq!(Blueprint::load(&dir.join("blueprint.yaml")).unwrap(), new);
        assert_eq!(read_folder(&dir).unwrap(), new.to_folder());
        let files = stage_files(&dir);
        assert!(files.contains(&"Self_review.md".to_string()), "{files:?}");
        assert!(!files.contains(&"self_review.md".to_string()), "{files:?}");
    }

    #[test]
    fn prompt_files_that_differ_only_by_case_are_not_saved() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        let mut bp = ready();
        let mut twin = bp.stage("self_review").unwrap().clone();
        twin.name = "Self_review".into();
        twin.prompt = "The twin.".into();
        bp.stages.insert("Self_review".into(), twin);
        assert!(matches!(
            save_folder(&Origin::Folder(dir.clone()), &bp, None),
            Err(SaveError::Invalid(_))
        ));
        assert!(!dir.exists());
    }

    #[test]
    fn prompt_keys_must_be_plain_stage_files() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("mine");
        for key in [
            "stages/../x.md",
            "stages/C:x.md",
            "stages/a b.md",
            "stages/sub/x.md",
            "stages/a\\b.md",
            "stages/.md",
            "stages/x.txt",
            "x.md",
            "../stages/x.md",
        ] {
            let mut folder = ready().to_folder();
            folder.prompts.insert(key.into(), "text".into());
            assert!(
                matches!(
                    write_folder(&Origin::Folder(dir.clone()), &folder, Expect::Nothing),
                    Err(SaveError::Invalid(_))
                ),
                "{key}"
            );
        }
        assert!(!dir.exists());
        assert!(save_folder(&Origin::Builtin, &ready(), None).is_err());
    }

    #[test]
    fn draft_keys_and_stamps_must_be_plain() {
        let data = tempfile::tempdir().unwrap();
        let draft = draft_of(ready());
        for key in ["", "..", "../x", "a/b", "a\\b", "x..y", "C:x"] {
            assert!(save_draft(data.path(), key, &draft).is_err(), "{key}");
            assert_eq!(load_draft(data.path(), key), None, "{key}");
            assert!(clear_draft(data.path(), key).is_err(), "{key}");
        }
        assert!(!data.path().join("factory").exists());
        save_draft(data.path(), "my_flow-2.x", &draft).unwrap();
        let dir = data.path().join("factory").join("workflows").join("mine");
        let origin = Origin::Folder(dir.clone());
        save_folder(&origin, &ready(), None).unwrap();
        for stamp in ["", "..", "../x", "a/b", "1..2"] {
            assert!(delete(data.path(), &origin, stamp).is_err(), "{stamp}");
        }
        assert!(dir.join("blueprint.yaml").is_file());
        delete(data.path(), &origin, "2026-11-27T17.00").unwrap();
    }

    #[test]
    fn delete_refuses_a_path_outside_your_workflows() {
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let outside = elsewhere.path().join("mine");
        save_folder(&Origin::Folder(outside.clone()), &ready(), None).unwrap();
        let factory_dir = data.path().join("factory");
        for origin in [
            Origin::Folder(outside.clone()),
            Origin::Folder(
                factory_dir
                    .join("workflows")
                    .join("..")
                    .join("..")
                    .join("x"),
            ),
            Origin::Folder(factory_dir.join("workflows")),
            Origin::Folder(factory_dir.clone()),
            Origin::Legacy(elsewhere.path().to_path_buf()),
        ] {
            assert!(delete(data.path(), &origin, "s").is_err(), "{origin:?}");
        }
        assert!(outside.join("blueprint.yaml").is_file());
    }
}
