//! The Workflows page: every factory workflow in a list, the chosen one's
//! graph drawn from the workflow itself (not a run), and the problems that
//! would keep it from loading. A flag over the center like the Factory view
//! (`factory_view.rs`): while it is set the center draws this page instead
//! of the selected task's tabs and the tool panel is hidden. Opening one
//! closes the other. Not persisted; unsaved edits live in a draft file per
//! workflow (`workflow_store`).

use std::path::Path;

use ::factory::edit::{
    Problems, Worker, add_stage, delete_stage, effort_levels, problems, rename_stage, set_job,
    set_worker,
};
use ::factory::{Blueprint, ForemanJob, Layout, WorkflowFolder, layout, reruns_for};

use super::super::*;
use super::factory_graph::{
    BoxLook, GraphGeometry, graph_geometry, paint_edges, stage_box, stage_icon, with_loose_stages,
};
use super::factory_view::{fv_button, set_editor_text};
use super::new_task::{checkbox_box, task_input};
use crate::workspace::factory::{Origin, WorkflowSource, load_workflows, loaded_workflows};
use crate::workspace::factory_board::edge_label;
use crate::workspace::workflow_store::{
    Draft, SaveError, clear_draft, content_hash, delete, draft_key, duplicate, load_draft,
    read_folder, save_draft, save_folder,
};

/// The workflow list's width, as the Factory view's run list.
const LIST_W: f32 = 280.0;

/// The space around the graph.
const GRAPH_PAD: f32 = 10.0;

/// The side panel's width.
const PANEL_W: f32 = 320.0;

/// What the page has selected in the chosen workflow: the workflow itself
/// (empty space on the graph) or one of its stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    Workflow,
    Stage(String),
}

/// One of your workflows open for editing: the in-memory copy, the hash of
/// its files when they were opened (for telling a hand edit on disk since),
/// whether it differs from them, and its draft key.
#[derive(Debug, Clone)]
pub(crate) struct Edit {
    pub bp: Blueprint,
    pub opened_hash: Option<u64>,
    pub dirty: bool,
    pub folder_key: String,
}

/// What kind of entry a list row is, which decides what it offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    /// Shipped with the app: read-only, Duplicate only.
    Builtin,
    /// One of your workflows that loaded: editable.
    Yours,
    /// A workflow file that did not load: Delete only.
    Broken,
    /// One of your workflows that a later file of the same name replaces
    /// (New Task offers that one): Delete only.
    Replaced,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListRow {
    /// Into the page's sources.
    pub index: usize,
    pub label: String,
    pub kind: EntryKind,
    /// The row's second line: a broken file's error, or why the entry is
    /// not what New Task offers under its name.
    pub note: Option<String>,
}

/// An item of the header's ⋯ menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuItem {
    Rename,
    Duplicate,
    Delete,
}

impl MenuItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            MenuItem::Rename => "Rename",
            MenuItem::Duplicate => "Duplicate",
            MenuItem::Delete => "Delete",
        }
    }
}

/// The note of a workflow a later one of its name replaces.
const REPLACED_NOTE: &str = "replaced by another workflow of the same name";

/// The kind of `sources[i]`: a user workflow is [`EntryKind::Replaced`] when
/// a later user workflow that loaded has its name, as `loaded_workflows`
/// keeps the later one.
pub(crate) fn entry_kind(sources: &[WorkflowSource], i: usize) -> EntryKind {
    let source = &sources[i];
    if source.origin == Origin::Builtin {
        return EntryKind::Builtin;
    }
    let Ok(bp) = &source.workflow else {
        return EntryKind::Broken;
    };
    let replaced = sources[i + 1..].iter().any(|later| {
        later.origin != Origin::Builtin
            && later.workflow.as_ref().is_ok_and(|w| w.name == bp.name)
    });
    if replaced {
        EntryKind::Replaced
    } else {
        EntryKind::Yours
    }
}

/// The list's rows: the built-ins first, then your workflows (broken ones
/// included) by name.
pub(crate) fn list_rows(sources: &[WorkflowSource]) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = (0..sources.len())
        .map(|index| {
            let source = &sources[index];
            let kind = entry_kind(sources, index);
            let note = match (kind, &source.workflow) {
                (EntryKind::Broken, Err(e)) => Some(e.clone()),
                (EntryKind::Replaced, _) => Some(REPLACED_NOTE.to_string()),
                (EntryKind::Yours, Ok(bp)) if source.replaces_builtin => {
                    Some(format!("replaces the built-in ‘{}’", bp.name))
                }
                _ => None,
            };
            ListRow {
                index,
                label: source.label.clone(),
                kind,
                note,
            }
        })
        .collect();
    // Stable: built-ins keep their order, same-name rows their file order.
    rows.sort_by_key(|r| (r.kind != EntryKind::Builtin).then(|| r.label.to_lowercase()));
    rows
}

/// Whether **Save** is offered: on your workflow, while nothing would keep
/// it from loading.
pub(crate) fn save_enabled(kind: EntryKind, problems: &Problems) -> bool {
    kind == EntryKind::Yours && problems.errors.is_empty()
}

/// The header's ⋯ menu for an entry of `kind`.
pub(crate) fn menu_items(kind: EntryKind) -> Vec<MenuItem> {
    match kind {
        EntryKind::Yours => vec![MenuItem::Rename, MenuItem::Duplicate, MenuItem::Delete],
        EntryKind::Builtin => vec![MenuItem::Duplicate],
        EntryKind::Broken | EntryKind::Replaced => vec![MenuItem::Delete],
    }
}

/// Your workflow `loaded` (as the list loaded it) opened for editing: its
/// files on disk as `saved` (none when they could not be read) and the
/// draft kept for `folder_key`. A draft is shown as it is, unsaved, with
/// the hash of the files it was based on, so a hand edit made since is
/// caught on Save; one equal to the saved workflow has nothing unsaved.
/// Without a draft: the saved files, else `loaded` itself (a hand-written
/// file whose prompts sit outside `stages/`).
pub(crate) fn open_edit(
    folder_key: String,
    loaded: &Blueprint,
    saved: Option<&WorkflowFolder>,
    draft: Option<&Draft>,
) -> Edit {
    let saved_hash = saved.map(content_hash);
    let saved_bp = saved
        .and_then(|f| Blueprint::from_folder(f).ok())
        .unwrap_or_else(|| loaded.clone());
    match draft {
        Some(d) if d.blueprint != saved_bp => Edit {
            bp: d.blueprint.clone(),
            opened_hash: d.base_hash,
            dirty: true,
            folder_key,
        },
        _ => Edit {
            bp: saved_bp,
            opened_hash: saved_hash,
            dirty: false,
            folder_key,
        },
    }
}

/// `source`, one of your workflows, opened for editing from disk: its files
/// as they are now and its draft, if any. `None` for a built-in or a file
/// that did not load.
pub(crate) fn open_source(data_dir: &Path, source: &WorkflowSource) -> Option<Edit> {
    let loaded = source.workflow.as_ref().ok()?;
    let key = draft_key(&source.origin)?;
    let dir = match &source.origin {
        Origin::Folder(dir) | Origin::Legacy(dir) => dir,
        Origin::Builtin => return None,
    };
    let saved = read_folder(dir)
        .inspect_err(|e| log::warn!("could not read the workflow in {}: {e}", dir.display()))
        .ok();
    let draft = load_draft(data_dir, &key);
    Some(open_edit(key, loaded, saved.as_ref(), draft.as_ref()))
}

/// Which of a stage's field lists a row is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Inputs,
    Outputs,
}

/// One change made in the panel (or by **+ Stage**), as [`apply_edit`]
/// applies it. Text comes as typed; empty text clears an optional key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditOp {
    /// The workflow's name.
    Name(String),
    Start(String),
    AddStage { after: Option<String> },
    DeleteStage(String),
    RenameStage { from: String, to: String },
    Worker { stage: String, worker: Worker },
    About { stage: String, text: String },
    /// `None` = the task's agent.
    Agent { stage: String, agent: Option<String> },
    Model { stage: String, text: String },
    /// `None` = the agent's default.
    Effort { stage: String, effort: Option<String> },
    Approval { stage: String, on: bool },
    MaxRounds { stage: String, rounds: Option<u32> },
    Job { stage: String, job: ForemanJob },
    AddField { stage: String, side: Side },
    RemoveField { stage: String, side: Side, index: usize },
    FieldName { stage: String, side: Side, index: usize, text: String },
    FieldDescription { stage: String, side: Side, index: usize, text: String },
    Prompt { stage: String, text: String },
    AddRoute { stage: String },
    RemoveRoute { stage: String, index: usize },
    RouteTarget { stage: String, index: usize, target: String },
    RouteWhen { stage: String, index: usize, text: String },
}

/// `text` trimmed, `None` when nothing is left.
fn optional(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Apply `op` to the workflow being edited, through the factory's edit
/// operations for stages. Returns whether the workflow changed; then it is
/// marked dirty (the caller keeps the draft). A value equal to what is
/// there already (as the file would hold it: trimmed, empty = unset), a
/// rename the factory refuses, or a row or stage that is not there changes
/// nothing, so filling an editor with the current value never dirties.
pub(crate) fn apply_edit(edit: &mut Edit, op: EditOp) -> bool {
    let before = edit.bp.clone();
    let bp = &mut edit.bp;
    fn fields(st: &mut ::factory::Stage, side: Side) -> &mut Vec<::factory::Field> {
        match side {
            Side::Inputs => &mut st.inputs,
            Side::Outputs => &mut st.outputs,
        }
    }
    match op {
        EditOp::Name(text) => bp.name = text.trim().to_string(),
        EditOp::Start(stage) => {
            if bp.stages.contains_key(&stage) {
                bp.start = stage;
            }
        }
        EditOp::AddStage { after } => {
            add_stage(bp, after.as_deref());
        }
        EditOp::DeleteStage(stage) => {
            if bp.stages.contains_key(&stage) {
                delete_stage(bp, &stage);
            }
        }
        EditOp::RenameStage { from, to } => {
            if bp.stages.contains_key(&from) {
                // Refused: nothing changes; the panel says why.
                let _ = rename_stage(bp, &from, &to);
            }
        }
        // The worker or job a stage has already: nothing to refit (doing
        // it again would rewrite its routes).
        EditOp::Worker { stage, worker } => {
            let app = bp.stage(&stage).is_some_and(|st| bp.is_foreman(st));
            if app != (worker == Worker::App) {
                set_worker(bp, &stage, worker);
            }
        }
        EditOp::Job { stage, job } => {
            if bp
                .stage(&stage)
                .is_some_and(|st| bp.is_foreman(st) && st.does.unwrap_or(ForemanJob::Deliver) != job)
            {
                set_job(bp, &stage, job);
            }
        }
        op => {
            let stage_name = match &op {
                EditOp::About { stage, .. }
                | EditOp::Agent { stage, .. }
                | EditOp::Model { stage, .. }
                | EditOp::Effort { stage, .. }
                | EditOp::Approval { stage, .. }
                | EditOp::MaxRounds { stage, .. }
                | EditOp::AddField { stage, .. }
                | EditOp::RemoveField { stage, .. }
                | EditOp::FieldName { stage, .. }
                | EditOp::FieldDescription { stage, .. }
                | EditOp::Prompt { stage, .. }
                | EditOp::AddRoute { stage }
                | EditOp::RemoveRoute { stage, .. }
                | EditOp::RouteTarget { stage, .. }
                | EditOp::RouteWhen { stage, .. } => stage.clone(),
                _ => return false,
            };
            let Some(st) = bp.stages.get_mut(&stage_name) else {
                return false;
            };
            match op {
                EditOp::About { text, .. } => {
                    st.about = (!text.trim().is_empty()).then_some(text);
                }
                EditOp::Agent { agent, .. } => st.agent = agent,
                EditOp::Model { text, .. } => st.model = optional(&text),
                EditOp::Effort { effort, .. } => st.effort = effort,
                EditOp::Approval { on, .. } => st.approval = on,
                EditOp::MaxRounds { rounds, .. } => st.max_rounds = rounds,
                EditOp::AddField { side, .. } => {
                    let list = fields(st, side);
                    let name = (1..)
                        .map(|n| format!("field_{n}"))
                        .find(|n| !list.iter().any(|f| f.name == *n))
                        .expect("unbounded range");
                    list.push(::factory::Field {
                        name,
                        description: String::new(),
                    });
                }
                EditOp::RemoveField { side, index, .. } => {
                    let list = fields(st, side);
                    if index < list.len() {
                        list.remove(index);
                    }
                }
                EditOp::FieldName {
                    side, index, text, ..
                } => {
                    if let Some(f) = fields(st, side).get_mut(index) {
                        f.name = text.trim().to_string();
                    }
                }
                EditOp::FieldDescription {
                    side, index, text, ..
                } => {
                    if let Some(f) = fields(st, side).get_mut(index) {
                        f.description = text.trim().to_string();
                    }
                }
                EditOp::Prompt { text, .. } => st.prompt = text,
                EditOp::AddRoute { .. } => st.to.push(::factory::Route {
                    stage: ::factory::END.to_string(),
                    when: None,
                }),
                EditOp::RemoveRoute { index, .. } => {
                    if index < st.to.len() {
                        st.to.remove(index);
                    }
                }
                EditOp::RouteTarget { index, target, .. } => {
                    if let Some(r) = st.to.get_mut(index) {
                        r.stage = target;
                    }
                }
                EditOp::RouteWhen { index, text, .. } => {
                    if let Some(r) = st.to.get_mut(index) {
                        r.when = optional(&text);
                    }
                }
                _ => {}
            }
        }
    }
    let changed = edit.bp != before;
    if changed {
        edit.dirty = true;
    }
    changed
}

/// Keep `edit` as its workflow's draft, on the files it was opened from.
pub(crate) fn keep_draft(data_dir: &Path, edit: &Edit) {
    let draft = Draft {
        base_hash: edit.opened_hash,
        blueprint: edit.bp.clone(),
    };
    if let Err(e) = save_draft(data_dir, &edit.folder_key, &draft) {
        log::warn!("could not keep the draft of ‘{}’: {e}", edit.bp.name);
    }
}

/// Drop `edit`'s draft, so reopening its workflow shows the saved files.
pub(crate) fn discard_draft(data_dir: &Path, edit: &Edit) {
    if let Err(e) = clear_draft(data_dir, &edit.folder_key) {
        log::warn!("could not drop the draft of ‘{}’: {e}", edit.bp.name);
    }
}

/// What **Save** came to.
#[derive(Debug)]
pub(crate) enum SaveOutcome {
    Saved,
    /// The files are not the ones the edit was opened from (edited by hand,
    /// gone, or unreadable when opened): ask before overwriting them.
    AskOverwrite,
    Failed(String),
}

/// Save `edit` over the workflow at `origin`. Without `overwrite`, only
/// over the files it was opened from; with it, over whatever is there now
/// (or afresh, when nothing is).
pub(crate) fn save_edit(origin: &Origin, edit: &Edit, overwrite: bool) -> SaveOutcome {
    let opened = if overwrite {
        let dir = match origin {
            Origin::Folder(dir) | Origin::Legacy(dir) => dir,
            Origin::Builtin => {
                return SaveOutcome::Failed("a built-in workflow is never written".into());
            }
        };
        match read_folder(dir) {
            Ok(current) => Some(content_hash(&current)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return SaveOutcome::Failed(e.to_string()),
        }
    } else {
        edit.opened_hash
    };
    match save_folder(origin, &edit.bp.to_folder(), opened) {
        Ok(_) => SaveOutcome::Saved,
        Err(SaveError::ChangedOnDisk) => SaveOutcome::AskOverwrite,
        // Opened without a hash: the save only creates, and the files are there.
        Err(SaveError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists && !overwrite => {
            SaveOutcome::AskOverwrite
        }
        Err(e) => SaveOutcome::Failed(e.to_string()),
    }
}

/// The question Save asks when the files changed since they were opened.
pub(crate) const OVERWRITE_QUESTION: &str =
    "The file changed on disk since you opened it. Overwrite it?";

/// The question Delete asks.
pub(crate) fn delete_question(name: &str) -> String {
    format!("Delete ‘{name}’? Runs that used it keep their own copy.")
}

/// The agent choices, as the file writes them: `None` = the task's agent.
const AGENT_CHOICES: [Option<&str>; 5] = [None, Some("claude-code"), Some("codex"), Some("pi"), Some("other")];

pub(crate) fn agent_label(agent: Option<&str>) -> String {
    match agent {
        None => "Task's agent".into(),
        Some("claude-code") => "Claude Code".into(),
        Some("codex") => "Codex".into(),
        Some("pi") => "Pi".into(),
        Some("other") => "Other agent".into(),
        Some(other) => other.to_string(),
    }
}

const JOB_CHOICES: [ForemanJob; 3] = [ForemanJob::Deliver, ForemanJob::OpenPr, ForemanJob::WatchCi];

pub(crate) fn job_label(job: ForemanJob) -> &'static str {
    match job {
        ForemanJob::Deliver => "Deliver",
        ForemanJob::OpenPr => "Open PR",
        ForemanJob::WatchCi => "Watch CI",
    }
}

pub(crate) fn effort_label(effort: Option<&str>) -> String {
    effort.unwrap_or("Default").to_string()
}

/// The efforts `st` may pick: Default, its agent's levels, and its own
/// value when that is none of them (a hand-written file), kept as it is.
pub(crate) fn effort_choices(st: &::factory::Stage) -> Vec<Option<String>> {
    let mut choices: Vec<Option<String>> = std::iter::once(None)
        .chain(effort_levels(st.agent.as_deref()).into_iter().map(|e| Some(e.to_string())))
        .collect();
    if let Some(e) = &st.effort
        && !choices.contains(&Some(e.clone()))
    {
        choices.push(Some(e.clone()));
    }
    choices
}

/// Whether `name` is a field name the file reads back as one: `[a-z_]`
/// then `[a-z0-9_]*` (the loader's own rule; a later line with any other
/// name is read as the line above's description).
fn is_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The names `sources[chosen]` may not take: every built-in's (a shadowed
/// one is not in `sources`) and every other user workflow's that loaded,
/// except one a later file replaces. A built-in's own name, and that of the
/// built-in a workflow of yours replaces, are its own to keep.
pub(crate) fn other_names(sources: &[WorkflowSource], chosen: usize) -> Vec<String> {
    let own_builtin = sources
        .get(chosen)
        .filter(|s| s.origin == Origin::Builtin || s.replaces_builtin)
        .and_then(|s| s.workflow.as_ref().ok())
        .map(|bp| bp.name.as_str());
    let mut names: Vec<String> = Blueprint::builtins()
        .into_iter()
        .map(|b| b.name)
        .filter(|n| Some(n.as_str()) != own_builtin)
        .collect();
    for (i, source) in sources.iter().enumerate() {
        if i == chosen
            || source.origin == Origin::Builtin
            || entry_kind(sources, i) == EntryKind::Replaced
        {
            continue;
        }
        if let Ok(bp) = &source.workflow
            && !names.contains(&bp.name)
        {
            names.push(bp.name.clone());
        }
    }
    names
}

/// The line under stage `stage`'s name in the graph: who works it, `app ·
/// <job>` for the app's own, else its agent (with its model and effort
/// when it sets them).
pub(crate) fn stage_line(bp: &Blueprint, stage: &str) -> String {
    let Some(st) = bp.stage(stage) else {
        return String::new();
    };
    if bp.is_foreman(st) {
        let job = match st.does.unwrap_or(ForemanJob::Deliver) {
            ForemanJob::Deliver => "Deliver",
            ForemanJob::OpenPr => "Open PR",
            ForemanJob::WatchCi => "Watch CI",
        };
        return format!("app · {job}");
    }
    let mut line = match st.agent.as_deref() {
        None => "Task's agent".to_string(),
        Some("other") => "Other agent".to_string(),
        Some(name) => agent_display(&AgentKind::from(name)),
    };
    if let Some(model) = st.model.as_deref() {
        line.push_str(&format!(" · {model}"));
    }
    if let Some(effort) = st.effort.as_deref() {
        line.push_str(&format!(" · {effort} effort"));
    }
    line
}

/// The agent whose icon stage `stage`'s box wears: the one it names, none
/// for the task's agent, "other agent" or the app's own stages (they
/// depend on the task).
pub(crate) fn stage_icon_kind(bp: &Blueprint, stage: &str) -> Option<AgentKind> {
    let st = bp.stage(stage).filter(|st| !bp.is_foreman(st))?;
    st.agent
        .as_deref()
        .filter(|a| *a != "other")
        .map(AgentKind::from)
}

/// The problems of the workflow shown for `sources[chosen]`.
pub(crate) fn shown_problems(bp: &Blueprint, sources: &[WorkflowSource], chosen: usize) -> Problems {
    let names = other_names(sources, chosen);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut found = problems(bp, &names);
    // The loader cannot catch these: a bad name on a later row reads back
    // as the row above's description, so Save would write something else.
    let mut bad_fields = Vec::new();
    for (key, st) in &bp.stages {
        for (side, list) in [("input", &st.inputs), ("output", &st.outputs)] {
            for f in list.iter().filter(|f| !is_field_name(&f.name)) {
                bad_fields.push(::factory::edit::Problem {
                    stage: Some(key.clone()),
                    text: format!(
                        "{side} ‘{}’ must start with a lowercase letter or _ and hold only lowercase letters, digits and _",
                        f.name
                    ),
                });
            }
        }
    }
    found.errors.splice(0..0, bad_fields);
    found
}

/// What the page works out once per change of the workflow it shows, not
/// per frame: its problems (a YAML round trip), its layout and its stages
/// the start never reaches.
struct Shown {
    problems: Problems,
    layout: Layout,
    unreachable: Vec<String>,
}

impl Shown {
    fn of(bp: &Blueprint, sources: &[WorkflowSource], chosen: usize) -> Shown {
        let reachable = bp.stage_order();
        let unreachable = bp
            .stages
            .keys()
            .filter(|k| !reachable.contains(&k.as_str()))
            .cloned()
            .collect();
        // `layout` already puts those in a last column; any it leaves out
        // still get a box.
        let layout = with_loose_stages(
            layout(bp, &reruns_for(bp, None)),
            bp.stages.keys().map(String::as_str),
        );
        Shown {
            problems: shown_problems(bp, sources, chosen),
            layout,
            unreachable,
        }
    }
}

pub(crate) struct WorkflowsView {
    /// The entry shown, by index into `sources`.
    pub chosen: Option<usize>,
    pub selected: Selection,
    /// The chosen workflow, when it is one of yours, as it is being edited.
    pub editing: Option<Edit>,
    /// Every workflow source, as `load_workflows` listed them.
    pub sources: Vec<WorkflowSource>,
    /// For the chosen workflow.
    shown: Option<Shown>,
    /// The header's ⋯ menu is open.
    menu_open: bool,
    /// Where the press on the ⋯ button being handled landed, so the open
    /// menu's outside-press handler leaves that press to the button.
    menu_press: Option<gpui::Point<Pixels>>,
    /// The page's own focus, so keys never reach the hidden tab.
    focus: FocusHandle,
    /// The text boxes of the header and the side panel, while one of your
    /// workflows is shown.
    panel: Option<Panel>,
    /// The side panel's open dropdown, by id.
    picker_open: Option<String>,
    /// As `menu_press`, for the open dropdown.
    picker_press: Option<gpui::Point<Pixels>>,
    /// A question under the header waiting on its answer.
    asking: Option<Ask>,
}

/// A question the page asks under its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// Save found the files changed on disk: Overwrite or Cancel.
    Overwrite,
    /// Delete or Cancel.
    Delete,
}

/// A text box of the header or the side panel: what it edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextField {
    /// The workflow's name in the header (where Rename puts the keyboard).
    HeaderName,
    /// The workflow's name in its panel.
    Name,
    StageName,
    About,
    Model,
    MaxRounds,
    Prompt,
    FieldName(Side, usize),
    FieldDescription(Side, usize),
    RouteWhen(usize),
}

/// The header's and side panel's text boxes for one of your workflows,
/// made afresh from the workflow whenever the selection changes or a click
/// changes it, and never while you type: typing changes the workflow
/// through them, never the other way round.
struct Panel {
    /// The stage the boxes are for; `None` for the workflow itself.
    stage: Option<String>,
    editors: Vec<(TextField, Entity<Editor>)>,
    /// Why the stage name typed was not taken (the stage keeps its name).
    stage_name_error: Option<String>,
    /// Why the max rounds typed was not taken.
    rounds_error: Option<String>,
    _subs: Vec<gpui::Subscription>,
}

impl Panel {
    fn editor(&self, field: TextField) -> Option<&Entity<Editor>> {
        self.editors.iter().find(|(f, _)| *f == field).map(|(_, e)| e)
    }
}

impl WorkflowsView {
    fn kind(&self) -> Option<EntryKind> {
        self.chosen
            .filter(|i| *i < self.sources.len())
            .map(|i| entry_kind(&self.sources, i))
    }

    /// The workflow drawn: the one being edited, else the chosen entry's
    /// as it loaded.
    fn shown_bp(&self) -> Option<&Blueprint> {
        if let Some(e) = &self.editing {
            return Some(&e.bp);
        }
        self.sources.get(self.chosen?)?.workflow.as_ref().ok()
    }

    /// Work out [`Shown`] again, after the chosen workflow changed.
    fn refresh(&mut self) {
        self.shown = match (self.chosen, self.shown_bp()) {
            (Some(i), Some(bp)) => Some(Shown::of(bp, &self.sources, i)),
            _ => None,
        };
    }
}

impl HarnessWorkspace {
    /// Whether a page (the Factory view or the Workflows page) covers the
    /// center, and the tool panel with it.
    pub(crate) fn center_covered(&self) -> bool {
        self.factory_view.is_some() || self.workflows_view.is_some()
    }

    /// Close whichever page covers the center (⌘W, or a tab shortcut);
    /// nothing happens when none does.
    pub(crate) fn close_center_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_factory_view(window, cx);
        self.close_workflows_view(window, cx);
    }

    /// Open the Workflows page (closing the Factory view), listing every
    /// workflow as it is on disk now and showing the first.
    pub(crate) fn open_workflows_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_factory_view(cx);
        if self.workflows_view.is_none() {
            let sources = load_workflows(&self.data_dir);
            let first = list_rows(&sources).first().map(|r| r.index);
            self.workflows_view = Some(WorkflowsView {
                chosen: None,
                selected: Selection::Workflow,
                editing: None,
                sources,
                shown: None,
                menu_open: false,
                menu_press: None,
                focus: cx.focus_handle(),
                panel: None,
                picker_open: None,
                picker_press: None,
                asking: None,
            });
            self.workflows_choose(first, window, cx);
        }
        if let Some(view) = &self.workflows_view {
            window.focus(&view.focus, cx);
        }
        self.menu = None;
        cx.notify();
    }

    /// Show `sources[index]`: one of your workflows opens for editing, from
    /// its draft when it has one.
    pub(crate) fn workflows_choose(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workflows_show(index, Selection::Workflow, window, cx);
    }

    /// [`Self::workflows_choose`], with `selected` selected when the
    /// workflow has it.
    fn workflows_show(
        &mut self,
        index: Option<usize>,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.chosen = index.filter(|i| *i < view.sources.len());
        view.menu_open = false;
        view.picker_open = None;
        view.asking = None;
        view.editing = view
            .chosen
            .filter(|i| entry_kind(&view.sources, *i) == EntryKind::Yours)
            .and_then(|i| open_source(&data_dir, &view.sources[i]));
        view.selected = match selected {
            Selection::Stage(s) if view.shown_bp().is_some_and(|bp| bp.stage(&s).is_some()) => {
                Selection::Stage(s)
            }
            _ => Selection::Workflow,
        };
        view.refresh();
        self.workflows_build_panel(window, cx);
        cx.notify();
    }

    /// Select the workflow itself or one of its stages.
    fn workflows_select(&mut self, selected: Selection, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.workflows_view.as_mut()
            && view.selected != selected
        {
            view.selected = selected;
            view.picker_open = None;
            self.workflows_build_panel(window, cx);
            cx.notify();
        }
    }

    /// List every workflow again as it is on disk (New Task's list too) and
    /// show the one at `origin` (none when `None` or gone), keeping
    /// `selected` when it has it.
    fn workflows_reload(
        &mut self,
        origin: Option<Origin>,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sources = load_workflows(&self.data_dir);
        self.factory.workflows = loaded_workflows(&sources);
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.sources = sources;
        let index = origin.and_then(|o| view.sources.iter().position(|s| s.origin == o));
        self.workflows_show(index, selected, window, cx);
    }

    /// Apply `op` to the workflow being edited (one of yours only): its
    /// draft is kept and its graph and problems worked out again. Returns
    /// whether it changed.
    fn workflows_edit(&mut self, op: EditOp, cx: &mut Context<Self>) -> bool {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return false;
        };
        if view.kind() != Some(EntryKind::Yours) {
            return false;
        }
        let Some(edit) = view.editing.as_mut() else {
            return false;
        };
        if !apply_edit(edit, op) {
            return false;
        }
        keep_draft(&data_dir, edit);
        view.refresh();
        cx.notify();
        true
    }

    /// A change made by a click rather than by typing: applied, the stage
    /// it adds selected, the one it deletes unselected (with a note when the
    /// start moved), and the panel's boxes made afresh.
    fn workflows_click(&mut self, op: EditOp, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.picker_open = None;
        let (start, keys): (String, Vec<String>) = match view.editing.as_ref() {
            Some(e) => (e.bp.start.clone(), e.bp.stages.keys().cloned().collect()),
            None => return,
        };
        if self.workflows_edit(op.clone(), cx) {
            let Some(view) = self.workflows_view.as_mut() else {
                return;
            };
            let bp = view.editing.as_ref().map(|e| &e.bp);
            match &op {
                EditOp::AddStage { .. } => {
                    if let Some(added) = bp.and_then(|bp| bp.stages.keys().find(|k| !keys.contains(k))) {
                        view.selected = Selection::Stage(added.clone());
                    }
                }
                EditOp::DeleteStage(stage) => {
                    let now = bp.map(|bp| bp.start.clone()).unwrap_or_default();
                    view.selected = Selection::Workflow;
                    if *stage == start && now != start {
                        self.set_note(format!(
                            "‘{stage}’ was the start stage; the workflow now starts at ‘{now}’."
                        ));
                    }
                }
                _ => {}
            }
        }
        self.workflows_build_panel(window, cx);
        cx.notify();
    }

    /// Make the header's and side panel's text boxes afresh from the
    /// workflow being edited and the selection; none for a workflow that
    /// is not yours.
    fn workflows_build_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.panel = None;
        let Some(edit) = view.editing.as_ref() else {
            return;
        };
        let bp = &edit.bp;
        let stage = match &view.selected {
            Selection::Stage(s) => bp.stage(s),
            Selection::Workflow => None,
        };
        // (what, text, multi-line, placeholder)
        let mut boxes: Vec<(TextField, String, bool, &str)> =
            vec![(TextField::HeaderName, bp.name.clone(), false, "Workflow name")];
        match stage {
            None => boxes.push((TextField::Name, bp.name.clone(), false, "Workflow name")),
            Some(st) => {
                let foreman = bp.is_foreman(st);
                boxes.push((TextField::StageName, st.name.clone(), false, "stage_name"));
                boxes.push((TextField::About, st.about.clone().unwrap_or_default(), true, "What the stage does, for people"));
                if !foreman {
                    boxes.push((TextField::Model, st.model.clone().unwrap_or_default(), false, "The agent's default"));
                    boxes.push((
                        TextField::MaxRounds,
                        st.max_rounds.map(|n| n.to_string()).unwrap_or_default(),
                        false,
                        "No cap",
                    ));
                    boxes.push((TextField::Prompt, st.prompt.clone(), true, "What the agent is asked to do"));
                }
                for (side, list) in [(Side::Inputs, &st.inputs), (Side::Outputs, &st.outputs)] {
                    for (i, f) in list.iter().enumerate() {
                        boxes.push((TextField::FieldName(side, i), f.name.clone(), false, "name"));
                        boxes.push((TextField::FieldDescription(side, i), f.description.clone(), false, "What it holds"));
                    }
                }
                if !(foreman && st.does == Some(ForemanJob::WatchCi)) {
                    for (i, r) in st.to.iter().enumerate() {
                        boxes.push((TextField::RouteWhen(i), r.when.clone().unwrap_or_default(), false, "Always"));
                    }
                }
            }
        }
        let stage = stage.map(|st| st.name.clone());
        let mut editors = Vec::with_capacity(boxes.len());
        let mut subs = Vec::with_capacity(boxes.len());
        for (field, text, multiline, placeholder) in boxes {
            let editor = cx.new(|cx| {
                let mut e = if multiline {
                    Editor::auto_height(3, 8, window, cx)
                } else {
                    Editor::single_line(window, cx)
                };
                e.set_placeholder_text(placeholder, window, cx);
                if !text.is_empty() {
                    e.set_text(text, window, cx);
                }
                e
            });
            subs.push(cx.subscribe(&editor, move |ws, editor, event, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    ws.workflows_typed(field, &editor, cx);
                }
            }));
            editors.push((field, editor));
        }
        if let Some(view) = self.workflows_view.as_mut() {
            view.panel = Some(Panel {
                stage,
                editors,
                stage_name_error: None,
                rounds_error: None,
                _subs: subs,
            });
        }
    }

    /// Text typed in one of the panel's boxes: applied to the workflow when
    /// it is a value it can hold, else the reason shown under the box.
    fn workflows_typed(&mut self, field: TextField, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let text = editor.read(cx).text(cx);
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        let Some(panel) = view.panel.as_mut() else {
            return;
        };
        // A box of an earlier panel (its subscription is gone with it).
        if panel.editor(field) != Some(editor) {
            return;
        }
        let stage = panel.stage.clone();
        let op = match (field, stage) {
            (TextField::HeaderName | TextField::Name, _) => {
                // The other name box shows the same name.
                let other = if field == TextField::Name {
                    TextField::HeaderName
                } else {
                    TextField::Name
                };
                if let Some(other) = panel.editor(other).cloned()
                    && other.read(cx).text(cx) != text
                {
                    set_editor_text(&other, &text, cx);
                }
                EditOp::Name(text)
            }
            (TextField::StageName, Some(from)) => {
                let Some(bp) = view.editing.as_ref().map(|e| &e.bp) else {
                    return;
                };
                if text != from
                    && let Err(e) = rename_stage(&mut bp.clone(), &from, &text)
                {
                    panel.stage_name_error = Some(e);
                    cx.notify();
                    return;
                }
                panel.stage_name_error = None;
                panel.stage = Some(text.clone());
                view.selected = Selection::Stage(text.clone());
                cx.notify();
                EditOp::RenameStage { from, to: text }
            }
            (TextField::MaxRounds, Some(stage)) => {
                let rounds = match text.trim() {
                    "" => None,
                    t => match t.parse::<u32>() {
                        Ok(n) => Some(n),
                        Err(_) => {
                            panel.rounds_error = Some("a whole number, or empty for no cap".into());
                            cx.notify();
                            return;
                        }
                    },
                };
                panel.rounds_error = None;
                cx.notify();
                EditOp::MaxRounds { stage, rounds }
            }
            (TextField::About, Some(stage)) => EditOp::About { stage, text },
            (TextField::Model, Some(stage)) => EditOp::Model { stage, text },
            (TextField::Prompt, Some(stage)) => EditOp::Prompt { stage, text },
            (TextField::FieldName(side, index), Some(stage)) => EditOp::FieldName { stage, side, index, text },
            (TextField::FieldDescription(side, index), Some(stage)) => {
                EditOp::FieldDescription { stage, side, index, text }
            }
            (TextField::RouteWhen(index), Some(stage)) => EditOp::RouteWhen { stage, index, text },
            _ => return,
        };
        self.workflows_edit(op, cx);
    }

    /// **Save** (guarded here too: the button's dimmed look takes no
    /// clicks away): your workflow, when nothing keeps it from loading,
    /// over the files it was opened from, or with `overwrite` over what is
    /// there now. Files changed since ask first. Saved, its draft goes and
    /// the list (New Task's too) is read again, the selection kept.
    fn workflows_save(&mut self, overwrite: bool, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        let (Some(i), Some(kind)) = (view.chosen, view.kind()) else {
            return;
        };
        let Some(edit) = view.editing.as_ref() else {
            return;
        };
        // Worked out from the workflow as it is now, not the last frame.
        if !save_enabled(kind, &shown_problems(&edit.bp, &view.sources, i)) {
            return;
        }
        let origin = view.sources[i].origin.clone();
        let name = edit.bp.name.clone();
        view.asking = None;
        match save_edit(&origin, edit, overwrite) {
            SaveOutcome::Saved => {
                discard_draft(&data_dir, edit);
                let selected = view.selected.clone();
                self.workflows_reload(Some(origin), selected, window, cx);
                self.set_note(format!("Saved ‘{name}’"));
            }
            SaveOutcome::AskOverwrite => view.asking = Some(Ask::Overwrite),
            SaveOutcome::Failed(e) => self.set_error_note(format!("Could not save ‘{name}’: {e}")),
        }
        cx.notify();
    }

    /// **Discard** (guarded here too): the unsaved changes go, and the
    /// workflow shows as it is on disk.
    fn workflows_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        let (Some(i), Some(edit)) = (view.chosen, view.editing.as_ref()) else {
            return;
        };
        if !edit.dirty {
            return;
        }
        discard_draft(&data_dir, edit);
        let origin = view.sources[i].origin.clone();
        let selected = view.selected.clone();
        self.workflows_reload(Some(origin), selected, window, cx);
    }

    /// **Duplicate** a built-in or one of yours (as saved: unsaved changes
    /// stay with the original's draft) into a new folder of yours, named
    /// `<name> (copy)`, and show the copy.
    fn workflows_duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_ref() else {
            return;
        };
        let (Some(i), Some(kind)) = (view.chosen, view.kind()) else {
            return;
        };
        if !matches!(kind, EntryKind::Builtin | EntryKind::Yours) {
            return;
        }
        let Ok(bp) = view.sources[i].workflow.as_ref() else {
            return;
        };
        let mut names: Vec<String> = Blueprint::builtins().into_iter().map(|b| b.name).collect();
        names.extend(
            view.sources
                .iter()
                .filter_map(|s| s.workflow.as_ref().ok().map(|w| w.name.clone())),
        );
        let folders: Vec<String> = view
            .sources
            .iter()
            .filter_map(|s| match &s.origin {
                Origin::Folder(dir) => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
        let workflows_dir = data_dir.join("factory").join("workflows");
        match duplicate(&workflows_dir, bp, &names, &folders) {
            Ok((dir, copy)) => {
                let origin = Origin::Folder(dir);
                // A draft left by an earlier workflow in that folder is not this one's.
                if let Some(key) = draft_key(&origin)
                    && let Err(e) = clear_draft(&data_dir, &key)
                {
                    log::warn!("could not drop the old draft {key}: {e}");
                }
                self.workflows_reload(Some(origin), Selection::Workflow, window, cx);
                self.set_note(format!("Duplicated as ‘{}’", copy.name));
            }
            Err(e) => {
                let name = bp.name.clone();
                self.set_error_note(format!("Could not duplicate ‘{name}’: {e}"));
            }
        }
        cx.notify();
    }

    /// **Delete**, answered: your workflow (or a file that did not load)
    /// moves to `factory/deleted/`, its draft goes, and nothing is chosen.
    fn workflows_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.asking = None;
        let (Some(i), Some(kind)) = (view.chosen, view.kind()) else {
            return;
        };
        if kind == EntryKind::Builtin {
            return;
        }
        let origin = view.sources[i].origin.clone();
        let name = view.sources[i].label.clone();
        match delete(&data_dir, &origin, &super::super::now_stamp()) {
            Ok(_) => {
                if let Some(key) = draft_key(&origin)
                    && let Err(e) = clear_draft(&data_dir, &key)
                {
                    log::warn!("could not drop the draft {key}: {e}");
                }
                self.workflows_reload(None, Selection::Workflow, window, cx);
                self.set_note(format!("Deleted ‘{name}’"));
            }
            Err(e) => self.set_error_note(format!("Could not delete ‘{name}’: {e}")),
        }
        cx.notify();
    }

    /// Close the Workflows page; the keyboard goes back to the active pane.
    /// Nothing happens when it is not open.
    pub(crate) fn close_workflows_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.take_workflows_view() {
            return;
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Drop the Workflows page (its unsaved edits are already in their
    /// drafts). `false` when it was not open.
    pub(crate) fn take_workflows_view(&mut self) -> bool {
        self.workflows_view.take().is_some()
    }

    /// Where the keyboard goes while the page is open: stays where it is
    /// inside the page, else the page itself. `false` when it is closed.
    pub(crate) fn focus_workflows_view(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(view) = &self.workflows_view else {
            return false;
        };
        if !view.focus.contains_focused(window, cx) {
            window.focus(&view.focus, cx);
        }
        true
    }

    /// The page, in place of the center while it is open.
    pub(crate) fn render_workflows_view(
        &self,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = &self.workflows_view else {
            return div().into_any_element();
        };
        div()
            .id("workflows-view")
            .track_focus(&view.focus)
            .flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(hx.bg0)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(LIST_W))
                    .h_full()
                    .min_h_0()
                    .bg(hx.bg1)
                    .border_r_1()
                    .border_color(hx.border)
                    .child(self.render_workflows_list(view, hx, cx)),
            )
            .child(
                div()
                    .id("workflows-main")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.render_workflow(view, hx, window, cx)),
            )
            .when(view.shown_bp().is_some(), |d| {
                d.child(
                    div()
                        .id("workflows-panel")
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w(px(PANEL_W))
                        .h_full()
                        .min_h_0()
                        .overflow_y_scroll()
                        .bg(hx.bg1)
                        .border_l_1()
                        .border_color(hx.border)
                        .child(self.render_workflow_panel(view, hx, cx)),
                )
            })
            .into_any_element()
    }

    /// The list: a `WORKFLOWS` heading over a row per entry.
    fn render_workflows_list(
        &self,
        view: &WorkflowsView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = list_rows(&view.sources)
            .into_iter()
            .map(|row| self.render_workflows_row(view, row, hx, cx));
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(34.0))
                    .px_3()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx1)
                    .child("WORKFLOWS"),
            )
            .child(
                div()
                    .id("workflows-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_1()
                    .pb_2()
                    .children(rows),
            )
            .into_any_element()
    }

    /// One entry's row: a warning icon for a file that did not load, its
    /// name and a `built-in` tag on one line, its note under them.
    fn render_workflows_row(
        &self,
        view: &WorkflowsView,
        row: ListRow,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = view.chosen == Some(row.index);
        let broken = row.kind == EntryKind::Broken;
        let dirty = selected && view.editing.as_ref().is_some_and(|e| e.dirty);
        let hover = if selected {
            row_hover_bg(hx, true)
        } else {
            hx.surface_hover
        };
        let index = row.index;
        let aria = match &row.note {
            Some(note) => format!("{}, {note}", row.label),
            None => row.label.clone(),
        };
        div()
            .id(gpui::SharedString::from(format!("workflows-row-{index}")))
            .role(gpui::Role::Button)
            .aria_label(aria)
            .aria_selected(selected)
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .pl(px(6.0))
            .pr_2()
            .py(px(8.0))
            .rounded_md()
            // Every row has the border, so selecting one moves nothing.
            .border_l(px(2.0))
            .border_color(if selected {
                hx.accent
            } else {
                gpui::transparent_black().into()
            })
            .cursor_pointer()
            .when(selected, |d| d.bg(selected_row_bg(hx)))
            .hover(move |d| d.bg(hover))
            .on_click(cx.listener(move |ws, _, window, cx| {
                if ws.workflows_view.as_ref().is_some_and(|v| v.chosen != Some(index)) {
                    ws.workflows_choose(Some(index), window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .when(broken, |d| {
                        d.child(
                            svg()
                                .path(WARNING_ICON)
                                .size(px(12.0))
                                .flex_none()
                                .text_color(hx.amber),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(if broken { hx.tx1 } else { hx.tx0 })
                            .child(row.label.clone()),
                    )
                    .when(dirty, |d| {
                        d.child(div().flex_none().size(px(6.0)).rounded_full().bg(hx.amber))
                    })
                    .when(row.kind == EntryKind::Builtin, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(hx.border2)
                                .text_xs()
                                .text_color(hx.tx2)
                                .child("built-in"),
                        )
                    }),
            )
            .children(row.note.map(|note| {
                div()
                    .id(gpui::SharedString::from(format!("workflows-row-note-{index}")))
                    .text_xs()
                    .text_color(if broken { hx.amber } else { hx.tx2 })
                    .truncate()
                    .tooltip(tip(note.clone()))
                    .child(note)
            }))
            .into_any_element()
    }

    /// The width the graph may take: the window less the sidebar, the list
    /// and the graph's margin.
    fn workflows_graph_width(&self, window: &Window) -> f32 {
        let mut w = f32::from(window.viewport_size().width);
        if self.prefs.sidebar_open {
            w -= self.prefs.sidebar_width + SPLITTER_W;
        }
        let panel = if self.workflows_view.as_ref().is_some_and(|v| v.shown_bp().is_some()) {
            PANEL_W + 1.0
        } else {
            0.0
        };
        w - LIST_W - 1.0 - panel - 2.0 * GRAPH_PAD
    }

    /// The chosen entry: its header, then its graph with **+ Stage** and
    /// its problems; a broken file, its error.
    fn render_workflow(
        &self,
        view: &WorkflowsView,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(index), Some(kind)) = (view.chosen, view.kind()) else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(hx.tx2)
                .child("Choose a workflow")
                .into_any_element();
        };
        let source = &view.sources[index];
        let header = self.render_workflow_header(view, kind, hx, cx);
        let mut col = div()
            .flex()
            .flex_col()
            .w_full()
            .child(header)
            .children(view.asking.map(|ask| self.render_workflow_question(view, ask, hx, cx)));
        let (Some(bp), Some(shown)) = (view.shown_bp(), view.shown.as_ref()) else {
            let error = source.workflow.as_ref().err().cloned().unwrap_or_default();
            return col
                .child(
                    div()
                        .px(px(GRAPH_PAD))
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .text_color(hx.tx1)
                                .child("This workflow file does not load, so New Task leaves it out."),
                        )
                        .child(div().text_xs().text_color(hx.amber).child(error)),
                )
                .into_any_element();
        };
        let geom = graph_geometry(&shown.layout, &[], px(self.workflows_graph_width(window)), |edge| {
            edge_label(bp, None, edge)
        });
        col = col.child(self.render_workflow_graph(view, bp, shown, &geom, hx, cx));
        if view.editing.is_some() {
            col = col.child(
                div().px(px(GRAPH_PAD)).child(
                    fv_button("workflows-add-stage", "+ Stage", false, true, hx)
                        .tooltip(tip("Add an agent stage that ends the workflow"))
                        .on_click(cx.listener(|ws, _, window, cx| {
                            let after = ws.workflows_view.as_ref().and_then(|v| match &v.selected {
                                Selection::Stage(stage) => Some(stage.clone()),
                                Selection::Workflow => None,
                            });
                            ws.workflows_click(EditOp::AddStage { after }, window, cx)
                        })),
                ),
            );
        }
        col.child(self.render_workflow_problems(&shown.problems, hx, cx))
            .into_any_element()
    }

    /// The header: the workflow's name, `unsaved changes` while it has
    /// some, **Discard**, **Save** and **⋯**.
    fn render_workflow_header(
        &self,
        view: &WorkflowsView,
        kind: EntryKind,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = match (view.shown_bp(), view.chosen) {
            (Some(bp), _) => bp.name.clone(),
            (None, Some(i)) => view.sources[i].label.clone(),
            (None, None) => String::new(),
        };
        let dirty = view.editing.as_ref().is_some_and(|e| e.dirty);
        let can_save = view
            .shown
            .as_ref()
            .is_some_and(|shown| save_enabled(kind, &shown.problems));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px(px(GRAPH_PAD))
            .py_2()
            .border_b_1()
            .border_color(hx.border)
            .child(match view.panel.as_ref().and_then(|p| p.editor(TextField::HeaderName)) {
                Some(editor) => div()
                    .id("workflows-name")
                    .w(px(240.0))
                    .min_w_0()
                    .child(task_input("Workflow name", editor, false, None, hx, cx))
                    .into_any_element(),
                None => div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(name)
                    .into_any_element(),
            })
            .when(dirty, |d| {
                d.child(div().flex_none().text_xs().text_color(hx.amber).child("unsaved changes"))
            })
            .child(div().flex_1())
            .child(
                fv_button("workflows-discard", "Discard", false, dirty, hx)
                    .tooltip(tip("Drop the unsaved changes"))
                    .on_click(cx.listener(|ws, _, window, cx| ws.workflows_discard(window, cx))),
            )
            .child(
                fv_button("workflows-save", "Save", true, can_save, hx)
                    .on_click(cx.listener(|ws, _, window, cx| ws.workflows_save(false, window, cx))),
            )
            .child(self.render_workflow_menu(view, kind, hx, cx))
            .into_any_element()
    }

    /// The header's **⋯** and, while it is open, its menu under it (see
    /// [`menu_items`]). A press outside the menu, or on an item, closes it;
    /// the button toggles it. Drawn the way the Factory view's run menu is.
    fn render_workflow_menu(
        &self,
        view: &WorkflowsView,
        kind: EntryKind,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = view.menu_open;
        let button = fv_button("workflows-menu", "⋯", false, true, hx)
            .aria_label("More workflow actions")
            .aria_expanded(open)
            .when(open, |d| d.bg(hx.surface2))
            // Capture phase: runs before the open menu's outside handler for
            // this same press, so that handler can leave it to the button.
            .capture_any_mouse_down(cx.listener(|ws, ev: &MouseDownEvent, _, _| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.menu_press = Some(ev.position);
                }
            }))
            .on_click(cx.listener(|ws, _, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.menu_open = !view.menu_open;
                    cx.notify();
                }
            }));
        let mut col = div().relative().flex_none().child(button);
        if !open {
            return col.into_any_element();
        }
        let items = menu_items(kind).into_iter().map(|item| {
            let color = if item == MenuItem::Delete { hx.red } else { hx.tx0 };
            div()
                .id(gpui::SharedString::from(format!("workflows-menu-{}", item.label())))
                .role(gpui::Role::Button)
                .aria_label(item.label())
                .px_2()
                .py_1()
                .rounded_md()
                .text_xs()
                .text_color(color)
                .cursor_pointer()
                .hover(|d| d.bg(tint(hx.tx0, 0.08)))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    if let Some(view) = ws.workflows_view.as_mut() {
                        view.menu_open = false;
                    }
                    ws.workflows_menu_item(item, window, cx);
                    cx.notify();
                }))
                .child(item.label())
        });
        let list = div()
            .mt_1()
            .min_w(px(120.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .children(items)
            .on_mouse_down_out(cx.listener(|ws, ev: &MouseDownEvent, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut()
                    && view.menu_press.take() != Some(ev.position)
                {
                    view.menu_open = false;
                    cx.notify();
                }
            }));
        // Deferred + anchored: drawn over the graph, its top-right under the
        // button's bottom-right, kept inside the window.
        col = col.child(
            div().absolute().top_full().right_0().child(gpui::deferred(
                gpui::anchored()
                    .anchor(gpui::Anchor::TopRight)
                    .snap_to_window()
                    .child(list),
            )),
        );
        col.into_any_element()
    }

    /// The workflow's graph: its routes on a canvas with their `when` on
    /// hover and their loop labels, a box per stage (dashed when the start
    /// never reaches it, outlined when selected). Clicking a box selects
    /// its stage, clicking around them the workflow. Scrolls sideways when
    /// it does not fit.
    fn render_workflow_graph(
        &self,
        view: &WorkflowsView,
        bp: &Blueprint,
        shown: &Shown,
        geom: &GraphGeometry,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = geom.scale();
        let size = geom.size();
        let edges = geom.edges.clone();
        let idle_color = hx.border2;
        let routes = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                paint_edges(&edges, bounds.origin, s, idle_color, idle_color, window)
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let hover_r = px(6.0);
        let targets = geom.edges.iter().enumerate().filter_map(|(i, edge)| {
            let when = edge.when.clone()?;
            let m = edge.midpoint();
            Some(
                div()
                    .id(gpui::SharedString::from(format!("workflows-edge-{i}")))
                    .absolute()
                    .left(m.x - hover_r)
                    .top(m.y - hover_r)
                    .size(hover_r * 2.0)
                    .rounded_full()
                    .tooltip(tip(when)),
            )
        });
        let labels = geom.edges.iter().filter_map(|edge| {
            let label = edge.label.clone()?;
            let at = edge.label_origin(s);
            Some(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .text_size(px(11.0 * s))
                    .line_height(px(14.0 * s))
                    .text_color(hx.tx2)
                    .child(label),
            )
        });
        let boxes = geom.boxes.iter().map(|(stage, b)| {
            let selected = view.selected == Selection::Stage(stage.clone());
            let loose = shown.unreachable.contains(stage);
            let line = stage_line(bp, stage);
            let icon = stage_icon_kind(bp, stage).map(|kind| stage_icon("workflows", stage, &kind, s));
            let look = BoxLook {
                edge: if selected { hx.accent } else { hx.border2 },
                fill: if selected { hx.surface2 } else { hx.bg1 },
                thick: selected,
                dashed: loose,
                name_color: if loose { hx.tx2 } else { hx.tx0 },
                aria: format!("{stage} stage, {line}"),
                line: (line, hx.tx2),
                icon,
                selected,
                hover: (!selected).then_some(hx.surface),
            };
            let about = bp.stage(stage).and_then(|st| st.about.clone());
            let click = stage.clone();
            stage_box(format!("workflows-stage-{stage}"), stage, *b, s, look)
                .when_some(about, |d, text| d.tooltip(tip(text)))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    // Not the graph's own click under it, which selects the
                    // workflow.
                    cx.stop_propagation();
                    ws.workflows_select(Selection::Stage(click.clone()), window, cx);
                }))
        });
        div()
            .id("workflows-graph")
            .flex_none()
            .w_full()
            .overflow_x_scroll()
            .p(px(GRAPH_PAD))
            .on_click(cx.listener(|ws, _, window, cx| {
                ws.workflows_select(Selection::Workflow, window, cx)
            }))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(size.width)
                    .h(size.height)
                    .child(routes)
                    .children(targets)
                    .children(labels)
                    .children(boxes),
            )
            .into_any_element()
    }

    /// Every problem, errors then warnings, one line each; a line naming a
    /// stage selects it.
    fn render_workflow_problems(
        &self,
        problems: &Problems,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let errors = problems.errors.iter().map(|p| (p, true));
        let warnings = problems.warnings.iter().map(|p| (p, false));
        let lines = errors.chain(warnings).enumerate().map(|(i, (p, error))| {
            let text = problem_line(p);
            let color = if error { hx.red } else { hx.amber };
            let stage = p.stage.clone();
            div()
                .id(gpui::SharedString::from(format!("workflows-problem-{i}")))
                .flex()
                .items_start()
                .gap_1p5()
                .px_1()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .child(
                    svg()
                        .path(WARNING_ICON)
                        .size(px(12.0))
                        .mt(px(1.0))
                        .flex_none()
                        .text_color(color),
                )
                .child(div().min_w_0().text_color(hx.tx1).child(text))
                .when_some(stage, |d, stage| {
                    d.role(gpui::Role::Button)
                        .cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.workflows_select(Selection::Stage(stage.clone()), window, cx)
                        }))
                })
        });
        let empty = problems.errors.is_empty() && problems.warnings.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px(px(GRAPH_PAD))
            .pt_3()
            .pb_4()
            .child(
                div()
                    .pb_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child("PROBLEMS"),
            )
            .when(empty, |d| d.child(div().text_xs().text_color(hx.tx2).child("none")))
            .children(lines)
            .into_any_element()
    }
}

/// One choice of a panel dropdown: its label, whether it is the value now,
/// and the change picking it makes.
struct Choice {
    label: String,
    current: bool,
    op: EditOp,
}

impl HarnessWorkspace {
    /// An item of the header's ⋯ menu: Rename puts the keyboard in the
    /// header's name box; Delete asks first.
    fn workflows_menu_item(&mut self, item: MenuItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.workflows_view.as_ref().and_then(|v| v.kind()) else {
            return;
        };
        if !menu_items(kind).contains(&item) {
            return;
        }
        match item {
            MenuItem::Rename => {
                if let Some(editor) = self
                    .workflows_view
                    .as_ref()
                    .and_then(|v| v.panel.as_ref())
                    .and_then(|p| p.editor(TextField::HeaderName))
                {
                    window.focus(&editor.focus_handle(cx), cx);
                }
            }
            MenuItem::Duplicate => self.workflows_duplicate(window, cx),
            MenuItem::Delete => {
                if let Some(view) = self.workflows_view.as_mut() {
                    view.asking = Some(Ask::Delete);
                }
            }
        }
    }

    /// The question under the header and its two answers.
    fn render_workflow_question(
        &self,
        view: &WorkflowsView,
        ask: Ask,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (text, yes) = match ask {
            Ask::Overwrite => (OVERWRITE_QUESTION.to_string(), "Overwrite"),
            Ask::Delete => {
                let name = view
                    .chosen
                    .and_then(|i| view.sources.get(i))
                    .map(|s| s.label.clone())
                    .unwrap_or_default();
                (delete_question(&name), "Delete")
            }
        };
        div()
            .id("workflows-question")
            .role(gpui::Role::Alert)
            .aria_label(text.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px(px(GRAPH_PAD))
            .py_2()
            .bg(tint(hx.amber, 0.10))
            .border_b_1()
            .border_color(hx.border)
            .child(div().flex_1().min_w_0().text_xs().text_color(hx.tx0).child(text))
            .child(
                fv_button("workflows-question-cancel", "Cancel", false, true, hx).on_click(cx.listener(
                    |ws, _, _, cx| {
                        if let Some(view) = ws.workflows_view.as_mut() {
                            view.asking = None;
                        }
                        cx.notify();
                    },
                )),
            )
            .child(
                fv_button("workflows-question-yes", yes, true, true, hx)
                    .when(ask == Ask::Delete, |d| d.border_color(hx.red).text_color(hx.red))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        // Only while the question is still up.
                        if ws.workflows_view.as_ref().and_then(|v| v.asking) != Some(ask) {
                            return;
                        }
                        match ask {
                            Ask::Overwrite => ws.workflows_save(true, window, cx),
                            Ask::Delete => ws.workflows_delete(window, cx),
                        }
                    })),
            )
            .into_any_element()
    }

    /// The side panel: the selected stage's settings, or the workflow's
    /// own (its name and start stage). Editable on your workflow; values
    /// only on a built-in.
    fn render_workflow_panel(
        &self,
        view: &WorkflowsView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bp) = view.shown_bp() else {
            return div().into_any_element();
        };
        // Editable only with its boxes made, for the selection drawn.
        let panel = view
            .panel
            .as_ref()
            .filter(|_| view.kind() == Some(EntryKind::Yours));
        let stage = match &view.selected {
            Selection::Stage(s) => bp.stage(s),
            Selection::Workflow => None,
        };
        let panel = panel.filter(|p| p.stage.as_deref() == stage.map(|st| st.name.as_str()));
        let mut col = div().flex().flex_col().gap_3().p_3();
        let title = match stage {
            Some(st) => format!("STAGE · {}", st.name),
            None => "WORKFLOW".to_string(),
        };
        col = col.child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx2)
                .truncate()
                .child(title),
        );
        let Some(st) = stage else {
            let start = Choice::list(
                bp.stages.keys().map(|k| (k.clone(), *k == bp.start, EditOp::Start(k.clone()))),
            );
            return col
                .child(panel_row(
                    "Name",
                    self.panel_text_box(panel, TextField::Name, "Name", bp.name.clone(), None, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Start stage",
                    self.panel_picker(view, panel.is_some(), "start", bp.start.clone(), start, hx, cx),
                    hx,
                ))
                .into_any_element();
        };
        let editable = panel.is_some();
        let foreman = bp.is_foreman(st);
        let name = st.name.clone();
        let error = panel.and_then(|p| p.stage_name_error.clone());
        col = col.child(panel_row(
            "Name",
            self.panel_text_box(panel, TextField::StageName, "Stage name", name.clone(), error, hx, cx),
            hx,
        ));
        let worker = Choice::list([
            ("Agent".to_string(), !foreman, EditOp::Worker { stage: name.clone(), worker: Worker::Agent }),
            ("App".to_string(), foreman, EditOp::Worker { stage: name.clone(), worker: Worker::App }),
        ]);
        let worker_label = if foreman { "App" } else { "Agent" };
        col = col
            .child(panel_row(
                "Worker",
                self.panel_picker(view, editable, "worker", worker_label.into(), worker, hx, cx),
                hx,
            ))
            .child(panel_row(
                "About",
                self.panel_text_box(panel, TextField::About, "About", st.about.clone().unwrap_or_default(), None, hx, cx),
                hx,
            ));
        if foreman {
            let job = st.does.unwrap_or(ForemanJob::Deliver);
            let jobs = Choice::list(JOB_CHOICES.map(|j| {
                (job_label(j).to_string(), j == job, EditOp::Job { stage: name.clone(), job: j })
            }));
            col = col.child(panel_row(
                "Job",
                self.panel_picker(view, editable, "job", job_label(job).into(), jobs, hx, cx),
                hx,
            ));
        } else {
            let mut agents: Vec<Option<String>> = AGENT_CHOICES.iter().map(|a| a.map(str::to_string)).collect();
            if !agents.contains(&st.agent) {
                agents.push(st.agent.clone());
            }
            let agent_choices = Choice::list(agents.into_iter().map(|a| {
                (
                    agent_label(a.as_deref()),
                    a == st.agent,
                    EditOp::Agent { stage: name.clone(), agent: a },
                )
            }));
            let efforts = Choice::list(effort_choices(st).into_iter().map(|e| {
                (
                    effort_label(e.as_deref()),
                    e == st.effort,
                    EditOp::Effort { stage: name.clone(), effort: e },
                )
            }));
            let rounds_error = panel.and_then(|p| p.rounds_error.clone());
            col = col
                .child(panel_row(
                    "Agent",
                    self.panel_picker(view, editable, "agent", agent_label(st.agent.as_deref()), agent_choices, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Model",
                    self.panel_text_box(panel, TextField::Model, "Model", st.model.clone().unwrap_or_default(), None, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Effort",
                    self.panel_picker(view, editable, "effort", effort_label(st.effort.as_deref()), efforts, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Max rounds",
                    self.panel_text_box(
                        panel,
                        TextField::MaxRounds,
                        "Max rounds",
                        st.max_rounds.map(|n| n.to_string()).unwrap_or_default(),
                        rounds_error,
                        hx,
                        cx,
                    ),
                    hx,
                ));
        }
        // Approval, on either worker.
        let on = st.approval;
        let approval_stage = name.clone();
        col = col.child(
            div()
                .id("workflows-approval")
                .role(gpui::Role::CheckBox)
                .aria_label("Ask me before moving on")
                .aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(if editable { hx.tx0 } else { hx.tx1 })
                .when(editable, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |ws, _, window, cx| {
                        let op = EditOp::Approval { stage: approval_stage.clone(), on: !on };
                        ws.workflows_click(op, window, cx);
                    }))
                })
                .child(checkbox_box(on, hx))
                .child("Ask me before moving on"),
        );
        for (side, list, label) in [(Side::Inputs, &st.inputs, "Inputs"), (Side::Outputs, &st.outputs, "Outputs")] {
            col = col.child(panel_row(label, self.panel_fields(panel, &name, side, list, hx, cx), hx));
        }
        if !foreman {
            col = col.child(
                panel_row(
                    "Prompt",
                    self.panel_text_box(panel, TextField::Prompt, "Prompt", st.prompt.clone(), None, hx, cx),
                    hx,
                )
                .font_family(hx.font_mono),
            );
        }
        col = col.child(panel_row("Routes", self.panel_routes(view, panel, bp, st, hx, cx), hx));
        if editable {
            let stage = name.clone();
            col = col.child(
                div().pt_1().child(
                    fv_button("workflows-delete-stage", "Delete stage", false, true, hx)
                        .text_color(hx.red)
                        .tooltip(tip("Delete the stage and every route to it"))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.workflows_click(EditOp::DeleteStage(stage.clone()), window, cx)
                        })),
                ),
            );
        }
        col.into_any_element()
    }

    /// A text setting: its box on your workflow, else its value (`—` when
    /// unset), with why the last text typed was not taken under it.
    #[allow(clippy::too_many_arguments)]
    fn panel_text_box(
        &self,
        panel: Option<&Panel>,
        field: TextField,
        label: &'static str,
        value: String,
        error: Option<String>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let control = match panel.and_then(|p| p.editor(field)) {
            Some(editor) => {
                let multiline = matches!(field, TextField::About | TextField::Prompt);
                task_input(label, editor, multiline, None, hx, cx).into_any_element()
            }
            None => panel_value(value, hx),
        };
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .w_full()
            .child(control)
            .children(error.map(|e| div().text_xs().text_color(hx.red).child(e)))
            .into_any_element()
    }

    /// A dropdown setting on your workflow (its value, then a list of the
    /// choices under it while open), else its value.
    #[allow(clippy::too_many_arguments)]
    fn panel_picker(
        &self,
        view: &WorkflowsView,
        editable: bool,
        id: &str,
        value: String,
        choices: Vec<Choice>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !editable {
            return panel_value(value, hx);
        }
        let open = view.picker_open.as_deref() == Some(id);
        let key = id.to_string();
        let button = div()
            .id(gpui::SharedString::from(format!("workflows-picker-{id}")))
            .role(gpui::Role::ComboBox)
            .aria_label(value.clone())
            .aria_expanded(open)
            .flex()
            .items_center()
            .gap_1()
            .w_full()
            .h(px(22.0))
            .px_1p5()
            .rounded_md()
            .bg(hx.bg0)
            .border_1()
            .border_color(if open { hx.accent } else { hx.border2 })
            .text_sm()
            .text_color(hx.tx0)
            .cursor_pointer()
            .capture_any_mouse_down(cx.listener(|ws, ev: &MouseDownEvent, _, _| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.picker_press = Some(ev.position);
                }
            }))
            .on_click(cx.listener(move |ws, _, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.picker_open = if view.picker_open.as_deref() == Some(key.as_str()) {
                        None
                    } else {
                        Some(key.clone())
                    };
                    cx.notify();
                }
            }))
            .child(div().flex_1().min_w_0().truncate().child(value))
            .child(div().flex_none().text_xs().text_color(hx.tx2).child("▾"));
        let mut col = div().relative().w_full().child(button);
        if !open {
            return col.into_any_element();
        }
        let items = choices.into_iter().enumerate().map(|(i, choice)| {
            let (op, current) = (choice.op, choice.current);
            div()
                .id(gpui::SharedString::from(format!("workflows-picker-{id}-{i}")))
                .role(gpui::Role::MenuItem)
                .aria_label(choice.label.clone())
                .aria_selected(choice.current)
                .px_2()
                .py_1()
                .rounded_md()
                .text_xs()
                .text_color(if choice.current { hx.accent } else { hx.tx0 })
                .cursor_pointer()
                .hover(|d| d.bg(tint(hx.tx0, 0.08)))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    if current {
                        // The value already: only the list closes.
                        if let Some(view) = ws.workflows_view.as_mut() {
                            view.picker_open = None;
                        }
                        cx.notify();
                    } else {
                        ws.workflows_click(op.clone(), window, cx)
                    }
                }))
                .child(choice.label)
        });
        let list = div()
            .id(gpui::SharedString::from(format!("workflows-picker-{id}-list")))
            .mt_1()
            .min_w(px(160.0))
            .max_h(px(260.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .children(items)
            .on_mouse_down_out(cx.listener(|ws, ev: &MouseDownEvent, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut()
                    && view.picker_press.take() != Some(ev.position)
                {
                    view.picker_open = None;
                    cx.notify();
                }
            }));
        col = col.child(div().absolute().top_full().left_0().child(gpui::deferred(
            gpui::anchored().anchor(gpui::Anchor::TopLeft).snap_to_window().child(list),
        )));
        col.into_any_element()
    }

    /// A stage's inputs or outputs: a name and description per row, with
    /// remove and add on your workflow.
    fn panel_fields(
        &self,
        panel: Option<&Panel>,
        stage: &str,
        side: Side,
        list: &[::factory::Field],
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tag = match side {
            Side::Inputs => "input",
            Side::Outputs => "output",
        };
        let rows = list.iter().enumerate().map(|(i, f)| {
            let row = div()
                .id(gpui::SharedString::from(format!("workflows-{tag}-{i}")))
                .flex()
                .flex_col()
                .gap_0p5()
                .w_full();
            let Some(p) = panel else {
                return row
                    .child(div().text_xs().font_family(hx.font_mono).text_color(hx.tx0).child(f.name.clone()))
                    .child(div().text_xs().text_color(hx.tx1).child(f.description.clone()))
                    .into_any_element();
            };
            let remove = stage.to_string();
            row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(p.editor(TextField::FieldName(side, i)).map(|e| {
                        div().flex_1().min_w_0().child(task_input("Field name", e, false, None, hx, cx))
                    }))
                    .child(
                        fv_button(format!("workflows-{tag}-{i}-remove"), "×", false, true, hx)
                            .aria_label(format!("Remove the {tag} ‘{}’", f.name))
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                let op = EditOp::RemoveField { stage: remove.clone(), side, index: i };
                                ws.workflows_click(op, window, cx)
                            })),
                    ),
            )
            .children(
                p.editor(TextField::FieldDescription(side, i))
                    .map(|e| task_input("Field description", e, false, None, hx, cx)),
            )
            .into_any_element()
        });
        let add = stage.to_string();
        let label = match side {
            Side::Inputs => "+ Input",
            Side::Outputs => "+ Output",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .when(list.is_empty() && panel.is_none(), |d| d.child(panel_value(String::new(), hx)))
            .children(rows)
            .when(panel.is_some(), |d| {
                d.child(
                    div().child(
                        fv_button(format!("workflows-add-{tag}"), label, false, true, hx).on_click(cx.listener(
                            move |ws, _, window, cx| {
                                ws.workflows_click(EditOp::AddField { stage: add.clone(), side }, window, cx)
                            },
                        )),
                    ),
                )
            })
            .into_any_element()
    }

    /// A stage's routes: per row, the stage it goes to and when; Watch CI's
    /// conditions are fixed (`green`, `red`), so only their targets change.
    fn panel_routes(
        &self,
        view: &WorkflowsView,
        panel: Option<&Panel>,
        bp: &Blueprint,
        st: &::factory::Stage,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fixed = bp.is_foreman(st) && st.does == Some(ForemanJob::WatchCi);
        let editable = panel.is_some();
        let targets: Vec<String> = bp
            .stages
            .keys()
            .cloned()
            .chain(std::iter::once(::factory::END.to_string()))
            .collect();
        let rows = st.to.iter().enumerate().map(|(i, r)| {
            let choices = Choice::list(targets.iter().map(|t| {
                (
                    t.clone(),
                    *t == r.stage,
                    EditOp::RouteTarget { stage: st.name.clone(), index: i, target: t.clone() },
                )
            }));
            let target = self.panel_picker(view, editable, &format!("route-{i}"), r.stage.clone(), choices, hx, cx);
            let when: AnyElement = match panel.and_then(|p| p.editor(TextField::RouteWhen(i))) {
                Some(editor) if !fixed => task_input("Condition", editor, false, None, hx, cx).into_any_element(),
                _ => panel_value(r.when.clone().unwrap_or_else(|| "always".into()), hx),
            };
            let remove = st.name.clone();
            div()
                .id(gpui::SharedString::from(format!("workflows-route-{i}")))
                .flex()
                .flex_col()
                .gap_0p5()
                .w_full()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_none().text_xs().text_color(hx.tx2).child("to"))
                        .child(div().flex_1().min_w_0().child(target))
                        .when(editable && !fixed, |d| {
                            d.child(
                                fv_button(format!("workflows-route-{i}-remove"), "×", false, true, hx)
                                    .aria_label(format!("Remove the route to {}", r.stage))
                                    .on_click(cx.listener(move |ws, _, window, cx| {
                                        let op = EditOp::RemoveRoute { stage: remove.clone(), index: i };
                                        ws.workflows_click(op, window, cx)
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_none().text_xs().text_color(hx.tx2).child("when"))
                        .child(div().flex_1().min_w_0().child(when)),
                )
        });
        let add = st.name.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .children(rows)
            .when(editable && !fixed, |d| {
                d.child(
                    div().child(
                        fv_button("workflows-add-route", "+ Route", false, true, hx).on_click(cx.listener(
                            move |ws, _, window, cx| ws.workflows_click(EditOp::AddRoute { stage: add.clone() }, window, cx),
                        )),
                    ),
                )
            })
            .into_any_element()
    }
}

impl Choice {
    fn list(items: impl IntoIterator<Item = (String, bool, EditOp)>) -> Vec<Choice> {
        items
            .into_iter()
            .map(|(label, current, op)| Choice { label, current, op })
            .collect()
    }
}

/// A setting of the side panel: its label over its control.
fn panel_row(label: &'static str, control: AnyElement, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .child(div().text_xs().text_color(hx.tx2).child(label))
        .child(control)
}

/// A setting's value where it cannot be changed (`—` when unset).
fn panel_value(value: String, hx: &HarnessTheme) -> AnyElement {
    let empty = value.trim().is_empty();
    div()
        .text_sm()
        .text_color(if empty { hx.tx2 } else { hx.tx0 })
        .child(if empty { "—".to_string() } else { value })
        .into_any_element()
}

/// The warning icon of a broken row and a problem line.
const WARNING_ICON: &str = "icons/warning.svg";

/// A problem as its line reads, the stage named: a message that quotes it
/// already (the loader's `"<stage>"`, the editor's `‘<stage>’`) as it is;
/// the others with `<stage>: ` in front.
pub(crate) fn problem_line(p: &::factory::edit::Problem) -> String {
    match &p.stage {
        Some(stage)
            if !p.text.contains(&format!("{stage:?}"))
                && !p.text.contains(&format!("‘{stage}’")) =>
        {
            format!("{stage}: {}", p.text)
        }
        _ => p.text.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn named(name: &str) -> Blueprint {
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        bp.name = name.to_string();
        bp
    }

    fn builtin(name: &str) -> WorkflowSource {
        WorkflowSource {
            origin: Origin::Builtin,
            workflow: Ok(Blueprint::builtin_named(name).unwrap()),
            replaces_builtin: false,
            label: name.to_string(),
        }
    }

    fn yours(folder: &str, name: &str) -> WorkflowSource {
        WorkflowSource {
            origin: Origin::Folder(PathBuf::from("/data/factory/workflows").join(folder)),
            workflow: Ok(named(name)),
            replaces_builtin: Blueprint::builtin_named(name).is_some(),
            label: name.to_string(),
        }
    }

    fn broken(folder: &str, error: &str) -> WorkflowSource {
        WorkflowSource {
            origin: Origin::Folder(PathBuf::from("/data/factory/workflows").join(folder)),
            workflow: Err(error.to_string()),
            replaces_builtin: false,
            label: folder.to_string(),
        }
    }

    #[test]
    fn a_problem_line_names_its_stage_once() {
        use ::factory::edit::Problem;
        let p = |stage: Option<&str>, text: &str| Problem {
            stage: stage.map(str::to_string),
            text: text.to_string(),
        };
        assert_eq!(
            problem_line(&p(Some("fixes"), "not reachable from the start")),
            "fixes: not reachable from the start"
        );
        assert_eq!(
            problem_line(&p(Some("fixes"), "stage \"fixes\" has no route")),
            "stage \"fixes\" has no route"
        );
        assert_eq!(
            problem_line(&p(Some("b"), "stages ‘a’ and ‘b’ differ only by letter case")),
            "stages ‘a’ and ‘b’ differ only by letter case"
        );
        // A stage whose name is a word of the message is still named.
        assert_eq!(
            problem_line(&p(Some("start"), "not reachable from the start")),
            "start: not reachable from the start"
        );
        assert_eq!(
            problem_line(&p(None, "the workflow needs a name")),
            "the workflow needs a name"
        );
    }

    #[test]
    fn a_stage_box_says_who_works_it() {
        let ready = Blueprint::builtin_named("Request to Ready PR").unwrap();
        assert_eq!(stage_line(&ready, "implement"), "Task's agent");
        assert_eq!(stage_line(&ready, "self_review"), "Other agent · high effort");
        assert_eq!(stage_line(&ready, "create_pr"), "app · Open PR");
        assert_eq!(stage_line(&ready, "gone"), "");
        assert_eq!(stage_icon_kind(&ready, "implement"), None);
        assert_eq!(stage_icon_kind(&ready, "self_review"), None);
        assert_eq!(stage_icon_kind(&ready, "create_pr"), None);
        let mut mine = ready.clone();
        let st = mine.stages.get_mut("implement").unwrap();
        st.agent = Some("codex".into());
        st.model = Some("m".into());
        assert_eq!(stage_line(&mine, "implement"), "Codex · m");
        assert_eq!(stage_icon_kind(&mine, "implement"), Some(AgentKind::Codex));
    }

    #[test]
    fn the_page_icons_are_served() {
        use gpui::AssetSource as _;
        for icon in [WARNING_ICON, "icons/list_tree.svg"] {
            assert!(
                crate::app_assets::AppAssets.load(icon).unwrap().is_some(),
                "{icon}"
            );
        }
    }

    #[test]
    fn list_rows_mark_builtins_broken_and_shadowing() {
        // As `load_workflows` lists them: the built-ins (Request to PR hidden
        // by yours), then your folders by path, then the legacy file.
        let sources = vec![
            builtin("Request to Ready PR"),
            yours("a", "Mine"),
            yours("b", "Zeta"),
            broken("broken", "unknown field `oops`"),
            yours("c", "Mine"),
            yours("my-pr", "Request to PR"),
        ];
        let rows = list_rows(&sources);
        let shape: Vec<(usize, &str, EntryKind, Option<&str>)> = rows
            .iter()
            .map(|r| (r.index, r.label.as_str(), r.kind, r.note.as_deref()))
            .collect();
        assert_eq!(
            shape,
            [
                (0, "Request to Ready PR", EntryKind::Builtin, None),
                (3, "broken", EntryKind::Broken, Some("unknown field `oops`")),
                (1, "Mine", EntryKind::Replaced, Some(REPLACED_NOTE)),
                (4, "Mine", EntryKind::Yours, None),
                (
                    5,
                    "Request to PR",
                    EntryKind::Yours,
                    Some("replaces the built-in ‘Request to PR’")
                ),
                (2, "Zeta", EntryKind::Yours, None),
            ]
        );
        // A broken file of a name never replaces anything.
        let sources = vec![yours("a", "Mine"), broken("b", "bad")];
        assert_eq!(entry_kind(&sources, 0), EntryKind::Yours);
        // The legacy file is yours like a folder.
        let legacy = WorkflowSource {
            origin: Origin::Legacy(PathBuf::from("/data/factory")),
            ..yours("x", "Old")
        };
        assert_eq!(entry_kind(&[legacy], 0), EntryKind::Yours);
    }

    #[test]
    fn save_is_enabled_only_without_errors_on_your_workflow() {
        let clean = Problems::default();
        let warned = Problems {
            errors: Vec::new(),
            warnings: vec![::factory::edit::Problem {
                stage: Some("x".into()),
                text: "not reachable from the start".into(),
            }],
        };
        let failing = Problems {
            errors: vec![::factory::edit::Problem {
                stage: None,
                text: "the workflow needs a name".into(),
            }],
            warnings: Vec::new(),
        };
        assert!(save_enabled(EntryKind::Yours, &clean));
        assert!(save_enabled(EntryKind::Yours, &warned), "warnings never block");
        assert!(!save_enabled(EntryKind::Yours, &failing));
        for kind in [EntryKind::Builtin, EntryKind::Broken, EntryKind::Replaced] {
            assert!(!save_enabled(kind, &clean), "{kind:?}");
        }
        // Through the real problems: a copy named like a built-in fails, a
        // fresh name passes; a built-in is never flagged against itself.
        let sources = vec![builtin("Request to PR"), builtin("Request to Ready PR"), yours("a", "Mine")];
        assert!(shown_problems(&named("Mine"), &sources, 2).errors.is_empty());
        assert!(!shown_problems(&named("Request to PR"), &sources, 2).errors.is_empty());
        let ready = Blueprint::builtin_named("Request to Ready PR").unwrap();
        assert!(shown_problems(&ready, &sources, 1).errors.is_empty());
        // Another of your workflows' name is taken too, but not your own.
        let sources = vec![yours("a", "Mine"), yours("b", "Other")];
        assert!(!shown_problems(&named("Other"), &sources, 0).errors.is_empty());
        assert!(shown_problems(&named("Mine"), &sources, 0).errors.is_empty());
    }

    #[test]
    fn menu_items_per_entry_kind() {
        use MenuItem::*;
        assert_eq!(menu_items(EntryKind::Yours), [Rename, Duplicate, Delete]);
        assert_eq!(menu_items(EntryKind::Builtin), [Duplicate]);
        assert_eq!(menu_items(EntryKind::Broken), [Delete]);
        assert_eq!(menu_items(EntryKind::Replaced), [Delete]);
        let labels: Vec<&str> = [Rename, Duplicate, Delete].iter().map(|m| m.label()).collect();
        assert_eq!(labels, ["Rename", "Duplicate", "Delete"]);
    }

    #[test]
    fn a_draft_opens_as_unsaved() {
        let saved_bp = named("Mine");
        let saved = saved_bp.to_folder();
        let mut changed = saved_bp.clone();
        changed.stages.get_mut("self_review").unwrap().effort = Some("xhigh".into());
        let draft = Draft {
            base_hash: Some(41),
            blueprint: changed.clone(),
        };

        let e = open_edit("mine".into(), &saved_bp, Some(&saved), Some(&draft));
        assert_eq!(e.bp, changed);
        assert!(e.dirty);
        assert_eq!(e.folder_key, "mine");
        assert_eq!(
            e.opened_hash,
            Some(41),
            "the files the draft was based on, so a hand edit since shows on Save"
        );

        let e = open_edit("mine".into(), &saved_bp, Some(&saved), None);
        assert_eq!(e.bp, saved_bp);
        assert!(!e.dirty);
        assert_eq!(e.opened_hash, Some(content_hash(&saved)));

        // A draft of a workflow that would not load opens as it is.
        let mut broken = saved_bp.clone();
        broken.name = String::new();
        broken.stages.get_mut("triage").unwrap().to.clear();
        let draft = Draft {
            base_hash: None,
            blueprint: broken.clone(),
        };
        let e = open_edit("mine".into(), &saved_bp, Some(&saved), Some(&draft));
        assert_eq!(e.bp, broken);
        assert!(e.dirty);
        assert_eq!(e.opened_hash, None);

        // A draft equal to the saved workflow has nothing unsaved.
        let same = Draft {
            base_hash: Some(41),
            blueprint: saved_bp.clone(),
        };
        let e = open_edit("mine".into(), &saved_bp, Some(&saved), Some(&same));
        assert_eq!(e.bp, saved_bp);
        assert!(!e.dirty);
        assert_eq!(e.opened_hash, Some(content_hash(&saved)));

        // Files that cannot be read as a folder: the loaded workflow, no hash.
        let e = open_edit(".legacy-blueprint".into(), &saved_bp, None, None);
        assert_eq!(e.bp, saved_bp);
        assert_eq!(e.opened_hash, None);
        assert!(!e.dirty);
    }

    /// `bp` saved as your workflow `folder` under `data`, as the list loads it.
    fn saved_as(data: &std::path::Path, folder: &str, bp: &Blueprint) -> WorkflowSource {
        let dir = data.join("factory").join("workflows").join(folder);
        crate::workspace::workflow_store::save_folder(&Origin::Folder(dir.clone()), &bp.to_folder(), None)
            .unwrap();
        load_workflows(data)
            .into_iter()
            .find(|s| s.origin == Origin::Folder(dir.clone()))
            .unwrap()
    }

    fn stage<'a>(e: &'a Edit, name: &str) -> &'a ::factory::Stage {
        e.bp.stage(name).unwrap()
    }

    #[test]
    fn editing_a_field_marks_dirty_and_writes_a_draft() {
        let data = tempfile::tempdir().unwrap();
        let source = saved_as(data.path(), "mine", &named("Mine"));
        let mut e = open_source(data.path(), &source).unwrap();
        assert!(!e.dirty);
        let s = |n: &str| n.to_string();

        // What an editor holds already changes nothing, so making or
        // filling the panel's editors never marks the workflow dirty.
        let about = stage(&e, "implement").about.clone().unwrap();
        let prompt = stage(&e, "implement").prompt.clone();
        for op in [
            EditOp::Name(s("Mine ")),
            EditOp::RenameStage { from: s("implement"), to: s("implement") },
            EditOp::About { stage: s("implement"), text: about },
            EditOp::About { stage: s("handoff"), text: s("Done by openOrchestra itself: marks the pull request ready for review once the checks are green, or reports the answer.") },
            EditOp::Model { stage: s("implement"), text: s("  ") },
            EditOp::Effort { stage: s("self_review"), effort: Some(s("high")) },
            EditOp::MaxRounds { stage: s("ci_fixes"), rounds: Some(3) },
            EditOp::MaxRounds { stage: s("implement"), rounds: None },
            EditOp::Prompt { stage: s("implement"), text: prompt },
            EditOp::Approval { stage: s("spec"), on: true },
            EditOp::RouteWhen { stage: s("monitor_ci"), index: 0, text: s("green") },
            EditOp::RouteWhen { stage: s("implement"), index: 0, text: s(" ") },
            EditOp::Start(s("triage")),
            EditOp::Start(s("nowhere")),
            EditOp::FieldName { stage: s("triage"), side: Side::Inputs, index: 0, text: s("request") },
            EditOp::RemoveRoute { stage: s("implement"), index: 5 },
            // Picking the worker or job a stage has already leaves its
            // routes alone (a fresh job refits them).
            EditOp::Worker { stage: s("monitor_ci"), worker: Worker::App },
            EditOp::Worker { stage: s("implement"), worker: Worker::Agent },
            EditOp::Job { stage: s("monitor_ci"), job: ForemanJob::WatchCi },
            EditOp::Job { stage: s("handoff"), job: ForemanJob::Deliver },
            EditOp::Job { stage: s("implement"), job: ForemanJob::Deliver },
        ] {
            assert!(!apply_edit(&mut e, op.clone()), "{op:?}");
        }
        assert!(!e.dirty);
        assert!(load_draft(data.path(), "mine").is_none());

        // A change marks it dirty, and its draft keeps the files' hash.
        assert!(apply_edit(
            &mut e,
            EditOp::Effort { stage: s("self_review"), effort: Some(s("xhigh")) }
        ));
        assert!(e.dirty);
        keep_draft(data.path(), &e);
        let draft = load_draft(data.path(), "mine").unwrap();
        assert_eq!(draft.blueprint, e.bp);
        assert_eq!(draft.base_hash, e.opened_hash);
        assert!(e.opened_hash.is_some());
        // Reopening shows it, unsaved.
        let again = open_source(data.path(), &source).unwrap();
        assert!(again.dirty);
        assert_eq!(again.bp, e.bp);

        // Each field lands where the file keeps it.
        assert!(apply_edit(&mut e, EditOp::Name(s("  Mine 2 "))));
        assert_eq!(e.bp.name, "Mine 2");
        assert!(apply_edit(&mut e, EditOp::Model { stage: s("implement"), text: s(" opus ") }));
        assert_eq!(stage(&e, "implement").model.as_deref(), Some("opus"));
        assert!(apply_edit(&mut e, EditOp::Model { stage: s("implement"), text: s("") }));
        assert_eq!(stage(&e, "implement").model, None);
        assert!(apply_edit(&mut e, EditOp::About { stage: s("implement"), text: s(" ") }));
        assert_eq!(stage(&e, "implement").about, None);
        assert!(apply_edit(&mut e, EditOp::Agent { stage: s("self_review"), agent: Some(s("codex")) }));
        assert_eq!(stage(&e, "self_review").agent.as_deref(), Some("codex"));
        assert_eq!(stage(&e, "self_review").effort.as_deref(), Some("xhigh"), "kept");
        assert!(apply_edit(&mut e, EditOp::Effort { stage: s("self_review"), effort: None }));
        assert_eq!(stage(&e, "self_review").effort, None);
        assert!(apply_edit(&mut e, EditOp::Approval { stage: s("implement"), on: true }));
        assert!(stage(&e, "implement").approval);
        assert!(apply_edit(&mut e, EditOp::MaxRounds { stage: s("implement"), rounds: Some(4) }));
        assert_eq!(stage(&e, "implement").max_rounds, Some(4));
        assert!(apply_edit(&mut e, EditOp::Prompt { stage: s("implement"), text: s("Do it.\n") }));
        assert_eq!(stage(&e, "implement").prompt, "Do it.\n");

        // Inputs and outputs: a new row gets a name the file can hold.
        let inputs = stage(&e, "triage").inputs.len();
        assert!(apply_edit(&mut e, EditOp::AddField { stage: s("triage"), side: Side::Inputs }));
        assert!(apply_edit(&mut e, EditOp::AddField { stage: s("triage"), side: Side::Inputs }));
        let names: Vec<&str> = stage(&e, "triage").inputs[inputs..].iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["field_1", "field_2"]);
        assert!(apply_edit(&mut e, EditOp::FieldName { stage: s("triage"), side: Side::Inputs, index: inputs, text: s(" notes ") }));
        assert!(apply_edit(&mut e, EditOp::FieldDescription { stage: s("triage"), side: Side::Inputs, index: inputs, text: s(" what to keep in mind ") }));
        assert_eq!(stage(&e, "triage").inputs[inputs].name, "notes");
        assert_eq!(stage(&e, "triage").inputs[inputs].description, "what to keep in mind");
        assert!(apply_edit(&mut e, EditOp::RemoveField { stage: s("triage"), side: Side::Inputs, index: inputs + 1 }));
        assert_eq!(stage(&e, "triage").inputs.len(), inputs + 1);
        assert!(apply_edit(&mut e, EditOp::AddField { stage: s("triage"), side: Side::Outputs }));
        assert_eq!(stage(&e, "triage").outputs.last().unwrap().name, "field_1");

        // Routes.
        assert!(apply_edit(&mut e, EditOp::AddRoute { stage: s("implement") }));
        let last = stage(&e, "implement").to.len() - 1;
        assert_eq!(stage(&e, "implement").to[last].stage, "end");
        assert!(apply_edit(&mut e, EditOp::RouteTarget { stage: s("implement"), index: last, target: s("handoff") }));
        assert!(apply_edit(&mut e, EditOp::RouteWhen { stage: s("implement"), index: last, text: s(" in a hurry ") }));
        assert_eq!(
            stage(&e, "implement").to[last],
            ::factory::Route { stage: s("handoff"), when: Some(s("in a hurry")) }
        );
        assert!(apply_edit(&mut e, EditOp::RemoveRoute { stage: s("implement"), index: last }));
        assert_eq!(stage(&e, "implement").to.len(), last);

        // Stages, through the factory's own operations.
        assert!(apply_edit(&mut e, EditOp::RenameStage { from: s("self_review"), to: s("check") }));
        assert!(e.bp.stage("self_review").is_none());
        assert!(stage(&e, "implement").to.iter().any(|r| r.stage == "check"));
        assert!(!apply_edit(&mut e, EditOp::RenameStage { from: s("check"), to: s("end") }));
        assert!(!apply_edit(&mut e, EditOp::RenameStage { from: s("check"), to: s("Triage") }));
        assert!(apply_edit(&mut e, EditOp::Worker { stage: s("check"), worker: Worker::App }));
        assert!(e.bp.is_foreman(stage(&e, "check")));
        assert_eq!(stage(&e, "check").agent, None);
        assert!(apply_edit(&mut e, EditOp::Job { stage: s("check"), job: ForemanJob::WatchCi }));
        assert_eq!(stage(&e, "check").does, Some(ForemanJob::WatchCi));
        assert!(apply_edit(&mut e, EditOp::Worker { stage: s("check"), worker: Worker::Agent }));
        assert_eq!(stage(&e, "check").does, None);
        assert!(apply_edit(&mut e, EditOp::AddStage { after: Some(s("check")) }));
        assert!(e.bp.stage("stage_1").is_some());
        assert!(apply_edit(&mut e, EditOp::DeleteStage(s("triage"))));
        assert!(e.bp.stage("triage").is_none());
        assert_ne!(e.bp.start, "triage", "the start moved on");
        assert!(apply_edit(&mut e, EditOp::Start(s("implement"))));
        assert_eq!(e.bp.start, "implement");
    }

    #[test]
    fn discard_restores_the_saved_workflow() {
        let data = tempfile::tempdir().unwrap();
        let saved = named("Mine");
        let source = saved_as(data.path(), "mine", &saved);
        let mut e = open_source(data.path(), &source).unwrap();
        assert!(apply_edit(&mut e, EditOp::DeleteStage("spec".into())));
        keep_draft(data.path(), &e);
        assert!(open_source(data.path(), &source).unwrap().dirty);

        discard_draft(data.path(), &e);
        assert!(load_draft(data.path(), "mine").is_none());
        let back = open_source(data.path(), &source).unwrap();
        assert!(!back.dirty);
        assert_eq!(back.bp, saved);
        assert_eq!(back.opened_hash, e.opened_hash);
        // Nothing on disk changed.
        let dir = data.path().join("factory/workflows/mine");
        assert_eq!(Blueprint::from_folder(&read_folder(&dir).unwrap()).unwrap(), saved);
    }

    #[test]
    fn changed_on_disk_asks_before_overwriting() {
        let data = tempfile::tempdir().unwrap();
        let source = saved_as(data.path(), "mine", &named("Mine"));
        let dir = data.path().join("factory/workflows/mine");
        let mut e = open_source(data.path(), &source).unwrap();
        assert!(apply_edit(&mut e, EditOp::Approval { stage: "implement".into(), on: true }));

        // Unchanged on disk: saved, and the edit now stands on what it wrote.
        assert!(matches!(save_edit(&source.origin, &e, false), SaveOutcome::Saved));
        let hash = content_hash(&read_folder(&dir).unwrap());
        assert_ne!(Some(hash), e.opened_hash);
        e.opened_hash = Some(hash);

        // Edited by hand since: asked, and nothing is written.
        let by_hand = {
            let mut bp = e.bp.clone();
            bp.stages.get_mut("triage").unwrap().about = Some("by hand".into());
            bp
        };
        crate::workspace::workflow_store::save_folder(&source.origin, &by_hand.to_folder(), Some(hash))
            .unwrap();
        assert!(apply_edit(&mut e, EditOp::Approval { stage: "triage".into(), on: true }));
        assert!(matches!(save_edit(&source.origin, &e, false), SaveOutcome::AskOverwrite));
        assert_eq!(Blueprint::from_folder(&read_folder(&dir).unwrap()).unwrap(), by_hand);

        // Overwrite: what is on disk now is replaced.
        assert!(matches!(save_edit(&source.origin, &e, true), SaveOutcome::Saved));
        assert_eq!(Blueprint::from_folder(&read_folder(&dir).unwrap()).unwrap(), e.bp);

        // Files that could not be read when opened ask too, and overwrite.
        e.opened_hash = None;
        assert!(matches!(save_edit(&source.origin, &e, false), SaveOutcome::AskOverwrite));
        assert!(matches!(save_edit(&source.origin, &e, true), SaveOutcome::Saved));

        // Gone from disk: asked, and Overwrite writes it afresh.
        std::fs::remove_dir_all(&dir).unwrap();
        e.opened_hash = Some(hash);
        assert!(matches!(save_edit(&source.origin, &e, false), SaveOutcome::AskOverwrite));
        assert!(matches!(save_edit(&source.origin, &e, true), SaveOutcome::Saved));
        assert_eq!(Blueprint::from_folder(&read_folder(&dir).unwrap()).unwrap(), e.bp);

        // A workflow that would not load is never written.
        let mut bad = e.clone();
        bad.bp.stages.get_mut("implement").unwrap().to.clear();
        assert!(matches!(save_edit(&source.origin, &bad, true), SaveOutcome::Failed(_)));
    }

    #[test]
    fn a_bad_field_name_blocks_save() {
        let sources = vec![yours("a", "Mine")];
        let mut bp = named("Mine");
        assert!(shown_problems(&bp, &sources, 0).errors.is_empty());
        // A later row with a bad name would read back as the row above's
        // description, so it is an error, not a silent change.
        bp.stages.get_mut("triage").unwrap().outputs[1].name = "Complexity".into();
        let p = shown_problems(&bp, &sources, 0);
        assert_eq!(p.errors.len(), 1, "{p:?}");
        assert_eq!(p.errors[0].stage.as_deref(), Some("triage"));
        assert!(p.errors[0].text.contains("‘Complexity’"), "{}", p.errors[0].text);
        bp.stages.get_mut("triage").unwrap().outputs[1].name = String::new();
        assert!(!shown_problems(&bp, &sources, 0).errors.is_empty());
    }

    #[test]
    fn effort_choices_keep_a_hand_written_value() {
        let mut bp = named("Mine");
        let choices = |bp: &Blueprint| effort_choices(bp.stage("self_review").unwrap());
        // Other agent: the union, after Default.
        let c = choices(&bp);
        assert_eq!(c[0], None);
        assert_eq!(c.len(), 1 + ::factory::edit::effort_levels(None).len());
        let st = bp.stages.get_mut("self_review").unwrap();
        st.agent = Some("claude-code".into());
        st.effort = Some("turbo".into());
        let c: Vec<Option<String>> = choices(&bp);
        let expect: Vec<Option<String>> = std::iter::once(None)
            .chain(["low", "medium", "high", "xhigh", "max", "turbo"].map(|e| Some(e.to_string())))
            .collect();
        assert_eq!(c, expect);
        assert_eq!(effort_label(None), "Default");
        assert_eq!(agent_label(Some("other")), "Other agent");
        assert_eq!(agent_label(None), "Task's agent");
        assert_eq!(agent_label(Some("claude-code")), "Claude Code");
        assert_eq!(job_label(ForemanJob::WatchCi), "Watch CI");
    }

    #[test]
    fn a_replaced_workflow_and_a_shadowed_builtin_take_no_name() {
        let names = |sources: &[WorkflowSource], chosen: usize| {
            let mut n = other_names(sources, chosen);
            n.sort();
            n
        };
        // The earlier "Mine" is replaced by the later: it does not hold the
        // name against the one New Task offers.
        let sources = vec![builtin("Request to PR"), yours("a", "Mine"), yours("b", "Mine")];
        assert_eq!(names(&sources, 2), ["Request to PR", "Request to Ready PR"]);
        assert!(shown_problems(&named("Mine"), &sources, 2).errors.is_empty());
        // The replaced one still sees the later one's name.
        assert!(names(&sources, 1).contains(&"Mine".to_string()));
        // Yours named like a built-in replaces it: that name is its own.
        let sources = vec![builtin("Request to Ready PR"), yours("my-pr", "Request to PR")];
        assert_eq!(names(&sources, 1), ["Request to Ready PR"]);
        assert!(
            shown_problems(&named("Request to PR"), &sources, 1)
                .errors
                .is_empty()
        );
        // Anyone else may not take it.
        let sources = vec![
            builtin("Request to Ready PR"),
            yours("my-pr", "Request to PR"),
            yours("c", "Other"),
        ];
        assert!(names(&sources, 2).contains(&"Request to PR".to_string()));
    }
}
