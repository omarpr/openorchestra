//! Loading the factory's workflows: the built-ins plus the user's own files
//! in the data directory, where each came from, the warnings a bad file
//! earns, and the lookup a run uses to find its workflow by name.

use super::*;

use ::factory::Blueprint;

/// The workflow every run falls back to, and New Task starts on.
pub(crate) const DEFAULT_WORKFLOW: &str = "Request to PR";

/// Where a listed workflow comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Shipped with the app; never written.
    Builtin,
    /// `<data_dir>/factory/workflows/<folder>`: the folder.
    Folder(PathBuf),
    /// The old single `<data_dir>/factory/blueprint.yaml`: its folder,
    /// `factory/`.
    Legacy(PathBuf),
}

impl Origin {
    /// The workflow's file, for a user source.
    fn file(&self) -> Option<PathBuf> {
        match self {
            Origin::Builtin => None,
            Origin::Folder(dir) | Origin::Legacy(dir) => Some(dir.join("blueprint.yaml")),
        }
    }
}

/// One entry of the workflow list: where it comes from, and the workflow
/// or why it did not load.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowSource {
    pub origin: Origin,
    pub workflow: Result<Blueprint, String>,
    /// A user workflow named like a built-in, whose entry it hides.
    pub replaces_builtin: bool,
    /// The workflow's name; for one that did not load, its folder name
    /// (`blueprint.yaml` for the legacy file).
    pub label: String,
}

/// Every workflow source: the built-ins, then each
/// `<data_dir>/factory/workflows/*/blueprint.yaml` (by path; folders whose
/// names start with `.` are skipped; one an interrupted save left aside is
/// put back first, and one a finished save left goes to `deleted/`) and
/// `<data_dir>/factory/blueprint.yaml`, loaded or not. A built-in that a
/// user workflow of its name replaces is left out. User workflows of the
/// same name are all listed; [`loaded_workflows`] keeps the later one.
pub(crate) fn load_workflows(data_dir: &Path) -> Vec<WorkflowSource> {
    let factory_dir = data_dir.join("factory");
    let workflows_dir = factory_dir.join("workflows");
    // Put back what an interrupted save set aside.
    for (dir, recovered) in [
        (
            &workflows_dir,
            super::workflow_store::recover_all(&workflows_dir, &super::now_stamp()),
        ),
        (&factory_dir, super::workflow_store::recover(&factory_dir)),
    ] {
        if let Err(e) = recovered {
            log::warn!(
                "could not recover an interrupted workflow save in {}: {e}",
                dir.display()
            );
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&workflows_dir)
        .into_iter()
        .flatten()
        .flatten()
        // `.<folder>.oo-saving` and `.<folder>.oo-old` are a save's, not workflows.
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path().join("blueprint.yaml"))
        // Not followed: a link or special file there is listed, as unreadable.
        .filter(|path| path.symlink_metadata().is_ok())
        .collect();
    files.sort();
    let mut user: Vec<WorkflowSource> = files
        .into_iter()
        .map(|file| {
            let dir = file.parent().expect("a file in a folder").to_path_buf();
            (Origin::Folder(dir), file)
        })
        .chain(
            Some((
                Origin::Legacy(factory_dir.clone()),
                factory_dir.join("blueprint.yaml"),
            ))
            .filter(|(_, file)| file.symlink_metadata().is_ok()),
        )
        .map(|(origin, file)| {
            let workflow = Blueprint::load(&file).map_err(|e| e.to_string());
            let label = match (&workflow, &origin) {
                (Ok(bp), _) => bp.name.clone(),
                (Err(_), Origin::Folder(dir)) => dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                (Err(_), _) => "blueprint.yaml".to_string(),
            };
            WorkflowSource {
                origin,
                workflow,
                replaces_builtin: false,
                label,
            }
        })
        .collect();
    let builtins = Blueprint::builtins();
    for source in &mut user {
        if let Ok(bp) = &source.workflow {
            source.replaces_builtin = builtins.iter().any(|b| b.name == bp.name);
        }
    }
    let replaced = |name: &str| {
        user.iter()
            .any(|s| s.replaces_builtin && s.workflow.as_ref().is_ok_and(|bp| bp.name == name))
    };
    let mut sources: Vec<WorkflowSource> = builtins
        .iter()
        .filter(|b| !replaced(&b.name))
        .map(|b| WorkflowSource {
            origin: Origin::Builtin,
            workflow: Ok(b.clone()),
            replaces_builtin: false,
            label: b.name.clone(),
        })
        .collect();
    sources.append(&mut user);
    sources
}

/// The workflows New Task offers: the built-ins, then each user workflow
/// of `sources` that loaded. One named like a workflow already listed takes
/// its place.
pub(crate) fn loaded_workflows(sources: &[WorkflowSource]) -> Vec<Blueprint> {
    let mut workflows = Blueprint::builtins();
    for source in sources.iter().filter(|s| s.origin != Origin::Builtin) {
        let Ok(bp) = &source.workflow else { continue };
        match workflows.iter_mut().find(|w| w.name == bp.name) {
            Some(slot) => *slot = bp.clone(),
            None => workflows.push(bp.clone()),
        }
    }
    workflows
}

/// A warning per user workflow of `sources` that did not load, and per one
/// that replaces an earlier user workflow of its name.
pub(crate) fn workflow_warnings(sources: &[WorkflowSource]) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut user_names: Vec<&str> = Vec::new();
    for source in sources {
        let Some(path) = source.origin.file() else {
            continue;
        };
        match &source.workflow {
            Err(e) => warnings.push(format!(
                "Factory workflow {} did not load ({e}); it is left out.",
                path.display()
            )),
            Ok(bp) if user_names.contains(&bp.name.as_str()) => warnings.push(format!(
                "Factory workflow {} has the same name as another one; it replaces it.",
                path.display()
            )),
            Ok(bp) => user_names.push(&bp.name),
        }
    }
    warnings
}

/// The workflow named `name` in `workflows`, else Request to PR (a run from
/// before snapshots, whose workflow is gone or was named `default`).
pub(crate) fn workflow_named<'a>(workflows: &'a [Blueprint], name: &str) -> &'a Blueprint {
    workflows
        .iter()
        .find(|w| w.name == name)
        .or_else(|| workflows.iter().find(|w| w.name == DEFAULT_WORKFLOW))
        .unwrap_or(&workflows[0])
}

/// What a start of a workflow that is no longer listed says.
pub(super) fn unlisted_workflow_note(workflow: &str) -> String {
    format!("The factory workflow ‘{workflow}’ is not listed any more.")
}
