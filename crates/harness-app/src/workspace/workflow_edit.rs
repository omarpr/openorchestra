//! Editing one of your factory workflows, without the UI: the copy being
//! edited, the changes the Workflows page makes to it, and what Save,
//! Discard and the drafts do with it.

use std::path::Path;

use ::factory::edit::{
    Worker, add_stage, delete_stage, effort_levels, rename_stage, set_job, set_split, set_worker,
};
use ::factory::{Blueprint, ForemanJob, WorkflowFolder};

use super::factory::{Origin, WorkflowSource};
use super::workflow_store::{
    Draft, SaveError, clear_draft, content_hash, draft_key, load_draft, overwrite_folder,
    read_folder, save_draft, save_folder,
};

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
    /// `None` = the agent's default.
    Model { stage: String, model: Option<String> },
    /// `None` = the agent's default.
    Effort { stage: String, effort: Option<String> },
    Approval { stage: String, on: bool },
    MaxRounds { stage: String, rounds: Option<u32> },
    Job { stage: String, job: ForemanJob },
    /// The workflow's permission level.
    SetPermissions(::factory::Permissions),
    /// The stage a split stage's items start at; `None`: it does not split.
    Split { stage: String, target: Option<String> },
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

/// A text box of the header or the side panel: what it edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextField {
    /// The workflow's name in the header (where Rename puts the keyboard).
    HeaderName,
    /// The workflow's name in its panel.
    Name,
    StageName,
    About,
    MaxRounds,
    Prompt,
    FieldName(Side, usize),
    FieldDescription(Side, usize),
    RouteWhen(usize),
}

/// The text boxes shown for `stage` (`None`: the workflow itself) of `bp`,
/// each with the text it is filled with: the header's name, then the
/// panel's. An app stage has no model, max rounds or prompt; Watch CI's
/// conditions are fixed, so they get no box.
pub(crate) fn boxes(bp: &Blueprint, stage: Option<&str>) -> Vec<(TextField, String)> {
    let mut out = vec![(TextField::HeaderName, bp.name.clone())];
    let Some(st) = stage.and_then(|s| bp.stage(s)) else {
        out.push((TextField::Name, bp.name.clone()));
        return out;
    };
    let foreman = bp.is_foreman(st);
    out.push((TextField::StageName, st.name.clone()));
    out.push((TextField::About, st.about.clone().unwrap_or_default()));
    if !foreman {
        out.push((
            TextField::MaxRounds,
            st.max_rounds.map(|n| n.to_string()).unwrap_or_default(),
        ));
        out.push((TextField::Prompt, st.prompt.clone()));
    }
    for (side, list) in [(Side::Inputs, &st.inputs), (Side::Outputs, &st.outputs)] {
        for (i, f) in list.iter().enumerate() {
            out.push((TextField::FieldName(side, i), f.name.clone()));
            out.push((TextField::FieldDescription(side, i), f.description.clone()));
        }
    }
    if !::factory::edit::routes_fixed(bp, st) {
        for (i, r) in st.to.iter().enumerate() {
            out.push((TextField::RouteWhen(i), r.when.clone().unwrap_or_default()));
        }
    }
    out
}

/// Whether box `field` takes several lines: About and Prompt. The others
/// hold one line (a name, a number, a field, a condition).
pub(crate) fn takes_lines(field: TextField) -> bool {
    matches!(field, TextField::About | TextField::Prompt)
}

/// `text` as box `field` keeps it: without line breaks in a one-line box
/// (pasted ones too), as it is in the others.
pub(crate) fn one_line(field: TextField, text: &str) -> String {
    if takes_lines(field) {
        text.to_string()
    } else {
        text.chars().filter(|c| !matches!(c, '\n' | '\r')).collect()
    }
}

/// What a box's new text comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Typed {
    /// The text the box already held (it was filled, not typed in).
    Unchanged,
    Change(EditOp),
    /// Not a value the workflow can hold; nothing changes, and this says why.
    Refused(String),
}

/// The text of box `field` (of `stage`, `None` for the workflow) going
/// from `before` to `text` ([`one_line`] in a one-line box). Only text
/// that differs from what the box held is a change, so filling a box with
/// a hand-written value (say a padded model, or one with a line break)
/// never rewrites it.
pub(crate) fn typed(
    bp: &Blueprint,
    field: TextField,
    stage: Option<&str>,
    before: &str,
    text: &str,
) -> Typed {
    if text == before {
        return Typed::Unchanged;
    }
    let text = one_line(field, text);
    if text == before {
        return Typed::Unchanged;
    }
    let op = match (field, stage.map(str::to_string)) {
        (TextField::HeaderName | TextField::Name, _) => EditOp::Name(text),
        (TextField::StageName, Some(from)) => {
            if text != from
                && let Err(e) = rename_stage(&mut bp.clone(), &from, &text)
            {
                return Typed::Refused(e);
            }
            EditOp::RenameStage { from, to: text }
        }
        (TextField::MaxRounds, Some(stage)) => {
            let rounds = match text.trim() {
                "" => None,
                t => match t.parse::<u32>() {
                    Ok(n) => Some(n),
                    Err(_) => return Typed::Refused("a whole number, or empty for no cap".into()),
                },
            };
            EditOp::MaxRounds { stage, rounds }
        }
        (TextField::About, Some(stage)) => EditOp::About { stage, text },
        (TextField::Prompt, Some(stage)) => EditOp::Prompt { stage, text },
        (TextField::FieldName(side, index), Some(stage)) => EditOp::FieldName {
            stage,
            side,
            index,
            text,
        },
        (TextField::FieldDescription(side, index), Some(stage)) => EditOp::FieldDescription {
            stage,
            side,
            index,
            text,
        },
        (TextField::RouteWhen(index), Some(stage)) => EditOp::RouteWhen { stage, index, text },
        _ => return Typed::Unchanged,
    };
    Typed::Change(op)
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
        EditOp::SetPermissions(permissions) => {
            if bp.permissions != permissions {
                ::factory::edit::set_permissions(bp, permissions);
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
        EditOp::Split { stage, target } => {
            if bp.stage(&stage).is_some_and(|st| !bp.is_foreman(st)) {
                set_split(bp, &stage, target.as_deref());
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
                EditOp::Agent { agent, .. } => {
                    // A model names one agent's model: another agent would
                    // be launched with a model it does not have.
                    if agent != st.agent {
                        st.model = None;
                    }
                    st.agent = agent;
                }
                EditOp::Model { model, .. } => st.model = model.as_deref().and_then(optional),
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
/// Not written: the note that says so.
pub(crate) fn keep_draft(data_dir: &Path, edit: &Edit) -> Result<(), String> {
    let draft = Draft {
        base_hash: edit.opened_hash,
        blueprint: edit.bp.clone(),
    };
    save_draft(data_dir, &edit.folder_key, &draft).map_err(|e| {
        log::warn!("could not keep the draft of ‘{}’: {e}", edit.bp.name);
        format!("Could not save the draft of ‘{}’: {e}", edit.bp.name)
    })
}

/// How often, at most, a workflow being typed into has its draft written.
pub(crate) const DRAFT_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// When the draft of a change made at `now` is due, the last one written
/// at `last`: `None` = now, else after this long.
pub(crate) fn draft_wait(
    last: Option<std::time::Instant>,
    now: std::time::Instant,
) -> Option<std::time::Duration> {
    let since = now.saturating_duration_since(last?);
    (since < DRAFT_EVERY).then(|| DRAFT_EVERY - since)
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
/// (a folder whose YAML is gone too, keeping its other files), or afresh
/// when nothing is.
pub(crate) fn save_edit(origin: &Origin, edit: &Edit, overwrite: bool) -> SaveOutcome {
    let saved = if overwrite {
        overwrite_folder(origin, &edit.bp)
    } else {
        save_folder(origin, &edit.bp, edit.opened_hash)
    };
    match saved {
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
pub(crate) const AGENT_CHOICES: [Option<&str>; 6] =
    [None, Some("claude-code"), Some("codex"), Some("pi"), Some("antigravity"), Some("other")];

pub(crate) fn agent_label(agent: Option<&str>) -> String {
    match agent {
        None => "Task's agent".into(),
        Some("claude-code") => "Claude Code".into(),
        Some("codex") => "Codex".into(),
        Some("pi") => "Pi".into(),
        Some("antigravity") => "Antigravity".into(),
        Some("muse") => "Muse".into(),
        Some("opencode") => "OpenCode".into(),
        Some("kimi") => "Kimi".into(),
        Some("other") => "Other agent".into(),
        Some(other) => other.to_string(),
    }
}

pub(crate) const JOB_CHOICES: [ForemanJob; 5] = [
    ForemanJob::Deliver,
    ForemanJob::WriteReport,
    ForemanJob::OpenPr,
    ForemanJob::WatchCi,
    ForemanJob::SyncBase,
];

/// The **Split into items starting at** choices for agent stage `stage` of
/// `bp`: none, then every other agent stage, each with whether it is the
/// stage's current one. The loader's rules (approval on, an `items`
/// output) are the problems list's to tell.
pub(crate) fn split_choices(bp: &Blueprint, stage: &str) -> Vec<(Option<String>, bool)> {
    let current = bp.stage(stage).and_then(|s| s.split.clone());
    std::iter::once(None)
        .chain(
            bp.stages
                .values()
                .filter(|s| s.name != stage && !bp.is_foreman(s))
                .map(|s| Some(s.name.clone())),
        )
        .map(|t| {
            let on = t == current;
            (t, on)
        })
        .collect()
}

/// A split choice's label: the stage, or `Don't split`.
pub(crate) fn split_label(target: Option<&str>) -> String {
    target.unwrap_or("Don't split").to_string()
}

/// The permission levels the editor offers, least trusting first.
pub(crate) const PERMISSION_CHOICES: [::factory::Permissions; 2] =
    [::factory::Permissions::Guarded, ::factory::Permissions::Unattended];

/// The warning under the Permissions control: only for `Unattended`.
pub(crate) fn permissions_warning(permissions: ::factory::Permissions) -> Option<&'static str> {
    (permissions == ::factory::Permissions::Unattended).then_some(PERMISSIONS_WARNING)
}

/// The fixed copy the editor warns with on `Unattended`.
pub(crate) const PERMISSIONS_WARNING: &str =
    "Agents run any command on this Mac without asking, and each run's folder is trusted automatically.";

pub(crate) fn job_label(job: ForemanJob) -> &'static str {
    match job {
        ForemanJob::Deliver => "Deliver",
        ForemanJob::OpenPr => "Open PR",
        ForemanJob::WatchCi => "Watch CI",
        ForemanJob::SyncBase => "Sync with base",
        ForemanJob::WriteReport => "Write report",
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

/// The CLI whose model catalog lists the models of stage agent `agent`:
/// the agents the factory hands a model to (see `stage_flags`). `None` for
/// the task's agent, which a workflow cannot know, and for other agents.
pub(crate) fn model_cli(agent: Option<&str>) -> Option<crate::review_overview::ReviewCli> {
    use crate::review_overview::ReviewCli;
    match agent {
        Some("claude-code") => Some(ReviewCli::ClaudeCode),
        Some("codex") => Some(ReviewCli::Codex),
        Some("pi") => Some(ReviewCli::Pi),
        _ => None,
    }
}

pub(crate) fn model_label(model: Option<&str>) -> String {
    model.unwrap_or("Default").to_string()
}

/// The models `st` may pick, as (label, model): Default, then `catalog`
/// (its agent's models, when known), then its own value when that is none
/// of them (a hand-written file, or a catalog not loaded yet), kept as it is.
pub(crate) fn model_choices(
    st: &::factory::Stage,
    catalog: &[crate::review_overview::models::ReviewModel],
) -> Vec<(String, Option<String>)> {
    let mut choices: Vec<(String, Option<String>)> = vec![(model_label(None), None)];
    for m in catalog {
        if choices.iter().all(|(_, id)| id.as_deref() != Some(m.id.as_str())) {
            let label = if m.label.is_empty() || m.label == m.id {
                m.id.clone()
            } else {
                format!("{} ({})", m.label, m.id)
            };
            choices.push((label, Some(m.id.clone())));
        }
    }
    if let Some(own) = &st.model
        && choices.iter().all(|(_, id)| id.as_ref() != Some(own))
    {
        choices.push((own.clone(), Some(own.clone())));
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::factory::load_workflows;

    fn named(name: &str) -> Blueprint {
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        bp.name = name.to_string();
        bp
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
        crate::workspace::workflow_store::save_folder(&Origin::Folder(dir.clone()), bp, None)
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
            EditOp::About { stage: s("handoff"), text: stage(&e, "handoff").about.clone().unwrap() },
            EditOp::Model { stage: s("implement"), model: Some(s("  ")) },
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
        keep_draft(data.path(), &e).unwrap();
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
        assert!(apply_edit(&mut e, EditOp::Model { stage: s("implement"), model: Some(s(" opus ")) }));
        assert_eq!(stage(&e, "implement").model.as_deref(), Some("opus"));
        assert!(apply_edit(&mut e, EditOp::Model { stage: s("implement"), model: None }));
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
    fn filling_the_boxes_never_edits() {
        // Hand-written values that the file form would tidy: padded, or
        // a max rounds of 0. Filling a box with one must not count.
        let mut e = open_edit("mine".into(), &named("Mine"), None, None);
        let st = e.bp.stages.get_mut("self_review").unwrap();
        st.model = Some(" opus ".into());
        st.about = Some("  padded  ".into());
        st.max_rounds = Some(0);
        st.outputs[0].description = " padded ".into();
        st.to[0].when = Some(" blocking ".into());
        // Line breaks a one-line box would not take: `when: |`, say.
        st.to[1].when = Some("nits\n".into());
        st.model = Some(" opus\n".into());
        e.bp.name = " Mine ".into();
        let mut selections: Vec<Option<String>> = vec![None];
        selections.extend(e.bp.stages.keys().cloned().map(Some));
        for stage in &selections {
            let filled = boxes(&e.bp, stage.as_deref());
            assert!(!filled.is_empty());
            for (field, text) in filled {
                assert_eq!(
                    typed(&e.bp, field, stage.as_deref(), &text, &text),
                    Typed::Unchanged,
                    "{stage:?} {field:?}"
                );
            }
        }
        assert!(!e.dirty);
        let st = Some("self_review");
        // What a box refuses, and why.
        assert!(matches!(
            typed(&e.bp, TextField::StageName, st, "self_review", "end"),
            Typed::Refused(_)
        ));
        assert!(matches!(
            typed(&e.bp, TextField::MaxRounds, st, "0", "two"),
            Typed::Refused(_)
        ));
        assert_eq!(
            typed(&e.bp, TextField::MaxRounds, st, "0", " 2 "),
            Typed::Change(EditOp::MaxRounds { stage: "self_review".into(), rounds: Some(2) })
        );
        assert_eq!(
            typed(&e.bp, TextField::HeaderName, None, " Mine ", "Ours"),
            Typed::Change(EditOp::Name("Ours".into()))
        );
    }

    #[test]
    fn single_line_boxes_take_no_line_breaks() {
        let bp = named("Mine");
        let st = Some("self_review");
        assert_eq!(
            typed(&bp, TextField::Name, None, "Mi", "Mi\nne\r\n"),
            Typed::Change(EditOp::Name("Mine".into()))
        );
        assert_eq!(typed(&bp, TextField::HeaderName, None, "Mine", "Mine\n"), Typed::Unchanged);
        let (field, desc) = (TextField::FieldDescription(Side::Outputs, 0), "one\ntwo: three");
        assert_eq!(
            typed(&bp, field, st, "", desc),
            Typed::Change(EditOp::FieldDescription {
                stage: "self_review".into(),
                side: Side::Outputs,
                index: 0,
                text: "onetwo: three".into(),
            })
        );
        for field in [
            TextField::StageName,
            TextField::MaxRounds,
            TextField::FieldName(Side::Inputs, 0),
            TextField::RouteWhen(0),
        ] {
            assert!(!takes_lines(field), "{field:?}");
            assert_eq!(one_line(field, "a\r\nb\n"), "ab", "{field:?}");
        }
        for field in [TextField::Prompt, TextField::About] {
            assert!(takes_lines(field), "{field:?}");
            assert_eq!(one_line(field, "a\nb"), "a\nb");
        }
        let Typed::Change(op) = typed(&bp, TextField::Prompt, st, "", "Do it.\nWell.") else {
            panic!("a change");
        };
        assert_eq!(op, EditOp::Prompt { stage: "self_review".into(), text: "Do it.\nWell.".into() });
    }

    #[test]
    fn a_draft_that_cannot_be_written_says_why() {
        let data = tempfile::tempdir().unwrap();
        // Where the drafts folder would go, a file.
        std::fs::write(data.path().join("factory"), "not a folder").unwrap();
        let e = open_edit("mine".into(), &named("Mine"), None, None);
        let why = keep_draft(data.path(), &e).unwrap_err();
        assert!(why.starts_with("Could not save the draft of ‘Mine’: "), "{why}");
        let fine = tempfile::tempdir().unwrap();
        assert_eq!(keep_draft(fine.path(), &e), Ok(()));
    }

    #[test]
    fn drafts_are_written_at_most_every_half_second() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        // The first change is written at once.
        assert_eq!(draft_wait(None, t0), None);
        // Typing on right after waits out the rest of the half second.
        let ms = Duration::from_millis;
        assert_eq!(draft_wait(Some(t0), t0 + ms(120)), Some(ms(380)));
        assert_eq!(draft_wait(Some(t0), t0 + ms(499)), Some(ms(1)));
        assert_eq!(draft_wait(Some(t0), t0 + DRAFT_EVERY), None);
        assert_eq!(draft_wait(Some(t0), t0 + ms(2000)), None);
    }

    #[test]
    fn discard_restores_the_saved_workflow() {
        let data = tempfile::tempdir().unwrap();
        let saved = named("Mine");
        let source = saved_as(data.path(), "mine", &saved);
        let mut e = open_source(data.path(), &source).unwrap();
        assert!(apply_edit(&mut e, EditOp::DeleteStage("spec".into())));
        keep_draft(data.path(), &e).unwrap();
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
        crate::workspace::workflow_store::save_folder(&source.origin, &by_hand, Some(hash))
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
    fn overwrite_saves_over_a_folder_whose_yaml_is_gone() {
        let data = tempfile::tempdir().unwrap();
        let source = saved_as(data.path(), "mine", &named("Mine"));
        let dir = data.path().join("factory/workflows/mine");
        let mut e = open_source(data.path(), &source).unwrap();
        assert!(apply_edit(&mut e, EditOp::Approval { stage: "implement".into(), on: true }));
        std::fs::write(dir.join("README.md"), "Mine.").unwrap();
        std::fs::remove_file(dir.join("blueprint.yaml")).unwrap();

        assert!(matches!(save_edit(&source.origin, &e, false), SaveOutcome::AskOverwrite));
        let saved = save_edit(&source.origin, &e, true);
        assert!(matches!(saved, SaveOutcome::Saved), "{saved:?}");
        assert_eq!(Blueprint::from_folder(&read_folder(&dir).unwrap()).unwrap(), e.bp);
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), "Mine.");
    }

    #[test]
    fn the_split_and_sync_with_base_can_be_picked() {
        let data = tempfile::tempdir().unwrap();
        let source = saved_as(data.path(), "mine", &named("Mine"));
        let mut e = open_source(data.path(), &source).unwrap();
        let s = |n: &str| n.to_string();
        let split = |stage: &str, target: Option<&str>| EditOp::Split {
            stage: s(stage),
            target: target.map(s),
        };
        // The plan splits at implement already: picking that changes nothing.
        assert!(!apply_edit(&mut e, split("plan", Some("implement"))));
        assert!(!e.dirty);
        assert!(apply_edit(&mut e, split("plan", None)));
        assert_eq!(stage(&e, "plan").split, None);
        assert!(apply_edit(&mut e, split("plan", Some("implement"))));
        assert_eq!(stage(&e, "plan").split.as_deref(), Some("implement"));
        // An app stage never splits.
        assert!(!apply_edit(&mut e, split("handoff", Some("implement"))));
        assert_eq!(stage(&e, "handoff").split, None);
        // The picker: Don't split, then every other agent stage (a stage
        // split into itself is the problems list's to tell).
        let choices = split_choices(&e.bp, "plan");
        assert_eq!(choices[0], (None, false));
        assert!(choices.contains(&(Some(s("implement")), true)));
        assert!(choices.iter().all(|(t, _)| {
            t.as_deref()
                .is_none_or(|t| t != "plan" && !e.bp.is_foreman(e.bp.stage(t).unwrap()))
        }));
        assert_eq!(split_label(None), "Don't split");
        assert_eq!(split_label(Some("implement")), "implement");
        // Sync with base is a job to pick.
        assert!(JOB_CHOICES.contains(&ForemanJob::SyncBase));
        assert_eq!(job_label(ForemanJob::SyncBase), "Sync with base");
        assert!(JOB_CHOICES.contains(&ForemanJob::WriteReport));
        assert_eq!(job_label(ForemanJob::WriteReport), "Write report");
        assert!(apply_edit(&mut e, EditOp::Job { stage: s("handoff"), job: ForemanJob::WriteReport }));
        assert_eq!(stage(&e, "handoff").does, Some(ForemanJob::WriteReport));
        assert!(apply_edit(&mut e, EditOp::Job { stage: s("handoff"), job: ForemanJob::SyncBase }));
        assert_eq!(stage(&e, "handoff").does, Some(ForemanJob::SyncBase));
        // The permission level is the workflow's own; the same value is no change.
        let unattended = ::factory::Permissions::Unattended;
        assert!(!apply_edit(&mut e, EditOp::SetPermissions(::factory::Permissions::Guarded)));
        assert!(apply_edit(&mut e, EditOp::SetPermissions(unattended)));
        assert_eq!(e.bp.permissions, unattended);
        assert!(!apply_edit(&mut e, EditOp::SetPermissions(unattended)));
    }

    #[test]
    fn permissions_control_sets_the_workflow_level() {
        use super::super::factory_board::permissions_label;
        use ::factory::Permissions::{Guarded, Unattended};
        let mut e = open_edit("mine".into(), &named("Mine"), None, None);
        // Both levels are offered, Guarded (the default) first.
        assert_eq!(PERMISSION_CHOICES, [Guarded, Unattended]);
        assert_eq!(permissions_label(Guarded), "Guarded");
        assert_eq!(permissions_label(Unattended), "Unattended");
        assert_eq!(e.bp.permissions, Guarded);
        // Choosing Unattended sets the workflow's level, and warns.
        assert_eq!(permissions_warning(Guarded), None);
        assert!(apply_edit(&mut e, EditOp::SetPermissions(Unattended)));
        assert_eq!(e.bp.permissions, Unattended);
        assert_eq!(
            permissions_warning(e.bp.permissions),
            Some("Agents run any command on this Mac without asking, and each run's folder is trusted automatically.")
        );
        // Choosing Guarded again takes it back, and the same level is no change.
        assert!(apply_edit(&mut e, EditOp::SetPermissions(Guarded)));
        assert_eq!(e.bp.permissions, Guarded);
        assert!(!apply_edit(&mut e, EditOp::SetPermissions(Guarded)));
    }

    #[test]
    fn a_new_agent_drops_the_old_agents_model() {
        let mut e = Edit { bp: named("Mine"), opened_hash: None, dirty: false, folder_key: "mine".into() };
        let s = |x: &str| x.to_string();
        let model = |e: &Edit| e.bp.stage("self_review").unwrap().model.clone();
        assert!(apply_edit(&mut e, EditOp::Agent { stage: s("self_review"), agent: Some(s("claude-code")) }));
        assert!(apply_edit(&mut e, EditOp::Model { stage: s("self_review"), model: Some(s("opus")) }));
        // The same agent picked again keeps it.
        apply_edit(&mut e, EditOp::Agent { stage: s("self_review"), agent: Some(s("claude-code")) });
        assert_eq!(model(&e).as_deref(), Some("opus"));
        assert!(apply_edit(&mut e, EditOp::Agent { stage: s("self_review"), agent: Some(s("codex")) }));
        assert_eq!(model(&e), None);
    }

    #[test]
    fn model_choices_list_the_agents_models_and_keep_a_hand_written_one() {
        use crate::review_overview::models::ReviewModel;
        let mut bp = named("Mine");
        let catalog = [
            ReviewModel { id: "opus".into(), label: "Opus".into() },
            ReviewModel { id: "sonnet".into(), label: "sonnet".into() },
        ];
        let st = bp.stages.get_mut("self_review").unwrap();
        st.model = None;
        let ids = |c: Vec<(String, Option<String>)>| c.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        assert_eq!(model_choices(st, &[]), vec![(s_("Default"), None)]);
        let c = model_choices(st, &catalog);
        assert_eq!(c[1].0, "Opus (opus)");
        assert_eq!(c[2].0, "sonnet", "a label that only repeats the id says it once");
        assert_eq!(ids(c), vec![None, Some(s_("opus")), Some(s_("sonnet"))]);
        st.model = Some("opus".into());
        assert_eq!(model_choices(st, &catalog).len(), 3, "a listed model is not repeated");
        st.model = Some("my-model".into());
        assert_eq!(ids(model_choices(st, &catalog)).last().unwrap().as_deref(), Some("my-model"));
        assert_eq!(model_cli(Some("claude-code")), Some(crate::review_overview::ReviewCli::ClaudeCode));
        assert_eq!(model_cli(Some("other")), None);
        assert_eq!(model_cli(None), None);
    }

    fn s_(x: &str) -> String {
        x.to_string()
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
        assert_eq!(agent_label(Some("antigravity")), "Antigravity");
        assert_eq!(agent_label(Some("muse")), "Muse");
        assert_eq!(agent_label(Some("opencode")), "OpenCode");
        assert_eq!(agent_label(Some("kimi")), "Kimi");
        assert_eq!(job_label(ForemanJob::WatchCi), "Watch CI");
    }

    // The editor offers each agent the factory can run, and only those.
    #[test]
    fn the_agent_picker_offers_the_factory_s_agents() {
        for choice in AGENT_CHOICES.into_iter().flatten().filter(|a| *a != "other") {
            let kind = worktrees::AgentKind::from(choice);
            assert!(crate::workspace::factory::factory_supported(&kind), "{choice}");
            assert!(::factory::STAGE_AGENTS.contains(&choice), "{choice}");
        }
        assert!(AGENT_CHOICES.contains(&Some("antigravity")));
    }
}
