//! Reload the Workflows page when a workflow changes on disk: by hand, by
//! an agent in a terminal, or by the page's own save. A recursive `notify`
//! watch on `<data_dir>/factory/`, alive while the page is open, sends the
//! changed paths (relative to `factory/`) the page cares about; the page
//! drains them like `diff_watch` (a 250 ms timer that is also the debounce)
//! and asks [`disk_action`] what to do.

use std::path::{Component, Path, PathBuf};

use crossbeam_channel::{Receiver, unbounded};
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::factory::Origin;

/// What the page does about a batch of changes on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiskAction {
    /// Nothing it shows changed (its own save, say).
    Ignore,
    /// The open workflow changed and has no unsaved changes: show it as it
    /// is on disk now.
    Reload,
    /// The open workflow changed under unsaved changes: ask before dropping
    /// them.
    AskReload,
    /// Another workflow came, went or changed (or the open one went): list
    /// them all again, keeping the chosen one when it is still there.
    ReloadList,
}

/// What to do about changes that touched the open workflow's files
/// (`open_folder_touched`) and/or the list (`list_touched`): `shown_hash`
/// is the hash of the files the page last loaded or saved for the open
/// workflow, `disk_hash` theirs now (`None`: gone or unreadable), `dirty`
/// whether it has unsaved changes. Unsaved changes are never dropped
/// without asking.
pub(crate) fn disk_action(
    shown_hash: Option<u64>,
    disk_hash: Option<u64>,
    dirty: bool,
    open_folder_touched: bool,
    list_touched: bool,
) -> DiskAction {
    if open_folder_touched {
        match disk_hash {
            // Gone (deleted or renamed) or unreadable: unsaved changes are
            // not dropped unasked; else the list no longer has it.
            None if dirty => return DiskAction::AskReload,
            None => return DiskAction::ReloadList,
            Some(_) if disk_hash != shown_hash => {
                return if dirty { DiskAction::AskReload } else { DiskAction::Reload };
            }
            // What the page shows already: its own save.
            Some(_) => {}
        }
    }
    if list_touched { DiskAction::ReloadList } else { DiskAction::Ignore }
}

/// `action`, unless it asks again about the very files the answer "Keep
/// mine" was given for: `kept` is the hash on disk then (`Some(None)`: the
/// files were gone), `None` when it was not given.
pub(crate) fn unless_kept(
    action: DiskAction,
    disk_hash: Option<u64>,
    kept: Option<Option<u64>>,
) -> DiskAction {
    if action == DiskAction::AskReload && kept == Some(disk_hash) {
        DiskAction::Ignore
    } else {
        action
    }
}

/// Whether a path under `factory/` (relative to it) can change what the
/// page lists or shows: anything under `workflows/`, and the legacy
/// `blueprint.yaml` and `stages/`. Drafts, deleted workflows, repo skills,
/// and a save's dot-named `.<name>.oo-saving` / `.oo-old` are not.
pub(crate) fn is_workflow_path(rel: &Path) -> bool {
    let mut names = rel.components().map(|c| match c {
        Component::Normal(name) => Some(name.to_string_lossy()),
        _ => None,
    });
    let workflow = match names.next().flatten() {
        Some(first) => match first.as_ref() {
            "workflows" | "stages" => true,
            "blueprint.yaml" => rel.components().count() == 1,
            _ => false,
        },
        None => false,
    };
    workflow
        && rel.components().all(|c| match c {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                // A save's marker (see workflow_store's `marker`); a folder
                // merely named `team.oo-old` is a workflow like any other.
                !(name.starts_with('.') && (name.ends_with(".oo-saving") || name.ends_with(".oo-old")))
            }
            _ => false,
        })
}

/// Which of the page's concerns the changed paths (relative to `factory/`)
/// touched: the files of the open workflow (at `open`, a folder under
/// `factory_dir` or the legacy one; `None` for a built-in or nothing
/// chosen), and the list (any other workflow path).
pub(crate) fn touched(factory_dir: &Path, open: Option<&Origin>, paths: &[PathBuf]) -> (bool, bool) {
    // The open folder, relative to `factory/`; for the legacy workflow,
    // its `blueprint.yaml` and `stages/`.
    let folder = match open {
        Some(Origin::Folder(dir)) => dir.strip_prefix(factory_dir).ok(),
        _ => None,
    };
    let legacy = matches!(open, Some(Origin::Legacy(_)));
    let (mut open_touched, mut list_touched) = (false, false);
    for rel in paths.iter().filter(|p| is_workflow_path(p)) {
        let is_open = match folder {
            Some(folder) => rel.starts_with(folder),
            None => legacy && (rel == Path::new("blueprint.yaml") || rel.starts_with("stages")),
        };
        if is_open {
            open_touched = true;
        } else {
            list_touched = true;
        }
    }
    (open_touched, list_touched)
}

/// A recursive watch on `factory/`, alive while this is. Dropping it (with
/// the page) stops the watch and disconnects `rx`.
pub(crate) struct WorkflowsWatch {
    _watcher: RecommendedWatcher,
    /// The changed workflow paths, relative to `factory/`.
    pub rx: Receiver<PathBuf>,
}

impl WorkflowsWatch {
    /// Watch `factory_dir` (made when missing) and everything under it.
    pub(crate) fn start(factory_dir: &Path) -> notify::Result<Self> {
        os_compat::private_fs::create_private_dirs(factory_dir).map_err(notify::Error::io)?;
        // Events arrive under the canonical path (macOS reports
        // `/private/var/...` for `/var/...`), so both are stripped.
        let canonical = std::fs::canonicalize(factory_dir).unwrap_or_else(|_| factory_dir.to_path_buf());
        let plain = factory_dir.to_path_buf();
        let (tx, rx) = unbounded();
        let root = canonical.clone();
        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let Ok(event) = res else { return }; // a backend hiccup; the next event re-syncs
            if !changes_files(&event.kind) {
                return;
            }
            for path in &event.paths {
                let rel = path.strip_prefix(&root).or_else(|_| path.strip_prefix(&plain));
                if let Ok(rel) = rel
                    && is_workflow_path(rel)
                {
                    let _ = tx.send(rel.to_path_buf());
                }
            }
        })?;
        watcher.watch(&canonical, RecursiveMode::Recursive)?;
        Ok(Self { _watcher: watcher, rx })
    }
}

/// Whether an event can change a file: not a read (the page's own reads
/// after a change would otherwise come back as changes), but a write
/// closing (how inotify reports a finished write) does.
fn changes_files(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const H1: Option<u64> = Some(1);
    const H2: Option<u64> = Some(2);

    #[test]
    fn equal_hashes_are_ignored() {
        assert_eq!(disk_action(H1, H1, false, true, false), DiskAction::Ignore);
        assert_eq!(disk_action(H1, H1, true, true, false), DiskAction::Ignore);
    }

    #[test]
    fn a_change_reloads_unless_dirty() {
        assert_eq!(disk_action(H1, H2, false, true, false), DiskAction::Reload);
        assert_eq!(disk_action(H1, H2, true, true, false), DiskAction::AskReload);
        // Opened from files that could not be read; now they can.
        assert_eq!(disk_action(None, H2, false, true, false), DiskAction::Reload);
    }

    #[test]
    fn another_workflow_reloads_the_list() {
        assert_eq!(disk_action(H1, H1, false, false, true), DiskAction::ReloadList);
        assert_eq!(disk_action(H1, H1, true, false, true), DiskAction::ReloadList);
        assert_eq!(disk_action(None, None, false, false, true), DiskAction::ReloadList);
    }

    #[test]
    fn the_open_folder_deleted_reloads_the_list() {
        assert_eq!(disk_action(H1, None, false, true, false), DiskAction::ReloadList);
        assert_eq!(disk_action(H1, None, false, true, true), DiskAction::ReloadList);
    }

    #[test]
    fn the_open_folder_gone_under_unsaved_changes_asks() {
        // Deleted, renamed or unreadable: the edit is not dropped unasked.
        assert_eq!(disk_action(H1, None, true, true, false), DiskAction::AskReload);
        assert_eq!(disk_action(H1, None, true, true, true), DiskAction::AskReload);
        assert_eq!(disk_action(None, None, true, true, false), DiskAction::AskReload);
    }

    #[test]
    fn nothing_touched_is_ignored() {
        assert_eq!(disk_action(H1, H2, true, false, false), DiskAction::Ignore);
    }

    #[test]
    fn an_unchanged_open_workflow_still_lists_the_others() {
        assert_eq!(disk_action(H1, H1, false, true, true), DiskAction::ReloadList);
    }

    #[test]
    fn own_save_then_hand_edit() {
        // The save made the shown hash H1; its own events find H1 on disk.
        let shown = H1;
        assert_eq!(disk_action(shown, H1, false, true, false), DiskAction::Ignore);
        // A hand edit after it.
        assert_eq!(disk_action(shown, H2, false, true, false), DiskAction::Reload);
    }

    #[test]
    fn keep_mine_is_not_asked_again_for_the_same_files() {
        assert_eq!(unless_kept(DiskAction::AskReload, H2, Some(H2)), DiskAction::Ignore);
        assert_eq!(unless_kept(DiskAction::AskReload, H2, Some(H1)), DiskAction::AskReload);
        assert_eq!(unless_kept(DiskAction::AskReload, H2, None), DiskAction::AskReload);
        assert_eq!(unless_kept(DiskAction::ReloadList, H2, Some(H2)), DiskAction::ReloadList);
        // Kept with the files gone: not asked again while they stay gone.
        assert_eq!(unless_kept(DiskAction::AskReload, None, Some(None)), DiskAction::Ignore);
        assert_eq!(unless_kept(DiskAction::AskReload, H1, Some(None)), DiskAction::AskReload);
        assert_eq!(unless_kept(DiskAction::AskReload, None, None), DiskAction::AskReload);
    }

    #[test]
    fn only_workflow_paths_count() {
        for p in [
            "workflows/mine/blueprint.yaml",
            "workflows/mine/stages/build.md",
            "workflows/mine",
            "workflows",
            "blueprint.yaml",
            "stages/build.md",
            "workflows/team.oo-old/blueprint.yaml",
            "workflows/team.oo-saving",
        ] {
            assert!(is_workflow_path(Path::new(p)), "{p}");
        }
        for p in [
            "drafts/mine.json",
            "drafts/mine.json.tmp",
            "deleted/mine-2026",
            "repos/x/verify/SKILL.md",
            "pretrusted.json",
            "workflows/.mine.oo-saving/blueprint.yaml",
            "workflows/.mine.oo-old",
            ".blueprint.yaml.oo-saving",
            ".stages.oo-old/build.md",
        ] {
            assert!(!is_workflow_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn touched_splits_the_open_folder_from_the_list() {
        let factory = Path::new("/data/factory");
        let mine = Origin::Folder(factory.join("workflows").join("mine"));
        let paths = |ps: &[&str]| ps.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            touched(factory, Some(&mine), &paths(&["workflows/mine/blueprint.yaml"])),
            (true, false)
        );
        assert_eq!(
            touched(factory, Some(&mine), &paths(&["workflows/mine-2/blueprint.yaml"])),
            (false, true)
        );
        assert_eq!(
            touched(factory, Some(&mine), &paths(&["workflows/mine", "workflows/other"])),
            (true, true)
        );
        assert_eq!(touched(factory, None, &paths(&["workflows/mine"])), (false, true));
        assert_eq!(touched(factory, Some(&Origin::Builtin), &paths(&["workflows/mine"])), (false, true));
        assert_eq!(touched(factory, Some(&mine), &paths(&["drafts/mine.json"])), (false, false));
    }

    #[test]
    fn touched_knows_the_legacy_files() {
        let factory = Path::new("/data/factory");
        let legacy = Origin::Legacy(factory.to_path_buf());
        let paths = |ps: &[&str]| ps.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(touched(factory, Some(&legacy), &paths(&["blueprint.yaml"])), (true, false));
        assert_eq!(touched(factory, Some(&legacy), &paths(&["stages/a.md"])), (true, false));
        assert_eq!(touched(factory, Some(&legacy), &paths(&["workflows/a"])), (false, true));
        // Not open, the legacy file is one of the list's.
        assert_eq!(touched(factory, None, &paths(&["blueprint.yaml"])), (false, true));
    }

    #[test]
    fn the_watch_sends_workflow_paths_relative_to_factory() {
        let data = tempfile::tempdir().unwrap();
        let factory = data.path().join("factory");
        let dir = factory.join("workflows").join("mine");
        // Made first: inotify watches each folder as it finds it.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(factory.join("drafts")).unwrap();
        let watch = WorkflowsWatch::start(&factory).unwrap();
        // Some backends need a moment before the first event counts.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(factory.join("drafts").join("mine.json"), "{}").unwrap();
        std::fs::write(dir.join("blueprint.yaml"), "name: Mine\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while std::time::Instant::now() < deadline {
            if let Ok(p) = watch.rx.recv_timeout(Duration::from_millis(100)) {
                seen.push(p);
                if seen.iter().any(|p| p.starts_with("workflows/mine")) {
                    break;
                }
            }
        }
        assert!(seen.iter().any(|p| p.starts_with("workflows/mine")), "{seen:?}");
        // Another draft written after the workflow's event, so its own event
        // (were it sent) lands in the window below.
        std::fs::write(factory.join("drafts").join("other.json"), "{}").unwrap();
        let until = std::time::Instant::now() + Duration::from_millis(500);
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            if let Ok(p) = watch.rx.recv_timeout(left) {
                seen.push(p);
            }
        }
        assert!(!seen.iter().any(|p| p.starts_with("drafts")), "{seen:?}");
    }
}
