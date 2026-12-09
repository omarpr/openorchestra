//! The Workflows page: every factory workflow in a list, the chosen one's
//! graph drawn from the workflow itself (not a run), and the problems that
//! would keep it from loading. A flag over the center like the Factory view
//! (`factory_view.rs`): while it is set the center draws this page instead
//! of the selected task's tabs and the tool panel is hidden. Opening one
//! closes the other. Not persisted; unsaved edits live in a draft file per
//! workflow (`workflow_store`).

use ::factory::edit::{Problems, problems};
use ::factory::{Blueprint, ForemanJob, Layout, layout, reruns_for};

use super::super::*;
use super::factory_graph::{
    BoxLook, GraphGeometry, GraphStyle, graph_geometry, paint_edges, stage_box, stage_icon, with_loose_stages,
};
use super::factory_view::fv_button;
use super::new_task::task_input;
use super::rail::{CENTER_PAGE_SECTION, factory_list_in_panel};
use super::workflows_chat::{ChatState, chat_width};
use super::workflows_panel::Panel;
use crate::workspace::factory::{Origin, WorkflowSource, load_workflows, loaded_workflows};
use crate::workspace::factory_board::edge_label;
use crate::workspace::workflow_edit::{
    Edit, EditOp, OVERWRITE_QUESTION, SaveOutcome, apply_edit, delete_question,
    TextField, discard_draft, draft_wait, keep_draft, open_source, save_edit,
};
use crate::workspace::workflow_store::{
    clear_draft, content_hash, delete, draft_key, duplicate, read_folder,
};
use crate::workspace::workflows_watch::{DiskAction, WorkflowsWatch, disk_action, touched, unless_kept};

/// The workflow list's width.
const LIST_W: f32 = 220.0;

/// The space around the graph, and the page's margin either side.
const GRAPH_PAD: f32 = 16.0;

/// The widest the details under the graph get: their boxes read badly
/// stretched across a wide window.
const PANEL_MAX_W: f32 = 640.0;

/// The header's name box and buttons are this tall.
const HEADER_H: f32 = 34.0;

/// The graph area's height in a window `viewport_h` tall: at least 260,
/// two fifths of a taller window.
pub(crate) fn graph_area_height(viewport_h: f32) -> f32 {
    (viewport_h * 0.4).max(260.0)
}

/// What the page has selected in the chosen workflow: the workflow itself
/// (empty space on the graph) or one of its stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    Workflow,
    Stage(String),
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
            ForemanJob::SyncBase => "Sync with base",
            ForemanJob::WriteReport => "Write report",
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

/// The problems of the workflow shown for `sources[chosen]`, in its own
/// folder when it has one.
pub(crate) fn shown_problems(bp: &Blueprint, sources: &[WorkflowSource], chosen: usize) -> Problems {
    let names = other_names(sources, chosen);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let folder = match sources.get(chosen).map(|s| &s.origin) {
        Some(Origin::Folder(dir)) => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        _ => None,
    };
    problems(bp, &names, folder.as_deref())
}

/// What the page works out once per change of the workflow it shows, not
/// per frame: its problems (a YAML round trip), its layout and its stages
/// the start never reaches.
pub(super) struct Shown {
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
    pub(super) shown: Option<Shown>,
    /// The header's ⋯ menu is open.
    pub(super) menu_open: bool,
    /// Where the press on the ⋯ button being handled landed, so the open
    /// menu's outside-press handler leaves that press to the button.
    pub(super) menu_press: Option<gpui::Point<Pixels>>,
    /// The page's own focus, so keys never reach the hidden tab.
    pub(super) focus: FocusHandle,
    /// The text boxes of the header and the details panel, while one of your
    /// workflows is shown.
    pub(super) panel: Option<Panel>,
    /// The details panel's open dropdown, by id.
    pub(super) picker_open: Option<String>,
    /// As `menu_press`, for the open dropdown.
    pub(super) picker_press: Option<gpui::Point<Pixels>>,
    /// A question under the header waiting on its answer.
    pub(super) asking: Option<Ask>,
    /// The workflow being edited changed since its draft was last written.
    draft_pending: bool,
    /// When its draft was last written: drafts are written at most every
    /// `DRAFT_EVERY` (half a second) while you type.
    draft_written: Option<std::time::Instant>,
    /// A timer is on its way to write the pending draft.
    draft_timer: bool,
    /// The watch on `factory/` that reloads the page when a workflow
    /// changes on disk; dropped with the page. `None` when it could not
    /// start.
    watch: Option<WorkflowsWatch>,
    /// The hash of the files on disk when "This workflow changed on disk."
    /// was asked, and of those "Keep mine" was answered for (not asked
    /// again until they change again, or another workflow is shown).
    disk_asked: Option<u64>,
    disk_kept: Option<Option<u64>>,
    /// The chat about the chosen workflow, in the column right of it.
    pub chat: ChatState,
}

/// A question the page asks under its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ask {
    /// Save found the files changed on disk: Overwrite or Cancel.
    Overwrite,
    /// Delete or Cancel.
    Delete,
    /// The open workflow changed on disk under unsaved changes: Reload
    /// (dropping them) or Keep mine.
    ChangedOnDisk,
}

/// The question [`Ask::ChangedOnDisk`] asks.
const CHANGED_ON_DISK: &str = "This workflow changed on disk.";

/// How often the page looks for changes on disk, and how long it lets a
/// burst of them settle before acting.
const WATCH_TICK: std::time::Duration = std::time::Duration::from_millis(250);

impl WorkflowsView {
    /// Write the pending draft of the workflow being edited, if any.
    /// Not written: the note that says so, for the workspace to show.
    #[must_use]
    fn flush_draft(&mut self, data_dir: &std::path::Path) -> Option<String> {
        if !std::mem::take(&mut self.draft_pending) {
            return None;
        }
        self.draft_written = Some(std::time::Instant::now());
        keep_draft(data_dir, self.editing.as_ref()?).err()
    }

    pub(super) fn kind(&self) -> Option<EntryKind> {
        self.chosen
            .filter(|i| *i < self.sources.len())
            .map(|i| entry_kind(&self.sources, i))
    }

    /// The workflow drawn: the one being edited, else the chosen entry's
    /// as it loaded.
    pub(super) fn shown_bp(&self) -> Option<&Blueprint> {
        if let Some(e) = &self.editing {
            return Some(&e.bp);
        }
        self.sources.get(self.chosen?)?.workflow.as_ref().ok()
    }

    /// Work out [`Shown`] again, after the chosen workflow changed.
    pub(super) fn refresh(&mut self) {
        self.shown = match (self.chosen, self.shown_bp()) {
            (Some(i), Some(bp)) => Some(Shown::of(bp, &self.sources, i)),
            _ => None,
        };
    }
}

impl HarnessWorkspace {
    /// Write the pending draft of the workflow being edited on the
    /// Workflows page now (on quit, say); a failure shows as a note.
    pub(crate) fn flush_workflows_draft(&mut self) {
        let data_dir = self.data_dir.clone();
        if let Some(why) = self.workflows_view.as_mut().and_then(|v| v.flush_draft(&data_dir)) {
            self.set_error_note(why);
        }
    }

    /// Whether a Factory page covers the center and its tool panel.
    pub(crate) fn center_covered(&self) -> bool {
        self.factory_view.is_some() || self.workflows_view.is_some() || self.schedules_view.is_some()
    }

    /// Close whichever page covers the center (⌘W, or a tab shortcut);
    /// nothing happens when none does. The rail leaves Factories with it
    /// ([`Self::rail_after_page_close`]); a rail click has set its own
    /// section by then, which stays.
    pub(crate) fn close_center_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.center_covered();
        self.close_factory_view(window, cx);
        self.close_workflows_view(window, cx);
        if self.schedules_view.take().is_some() {
            self.focus_active_pane(window, cx);
            cx.notify();
        }
        if was_open {
            self.rail_after_page_close(cx);
        }
    }

    /// The rail moves to the section that owns the center pages, its panel
    /// left open or folded as it is. Only the field changes: it is written
    /// with the next prefs save, so opening run after run writes nothing.
    pub(crate) fn show_center_page_section(&mut self) {
        self.prefs.rail_section = CENTER_PAGE_SECTION;
    }

    /// Open the Workflows page (closing the Factory view), listing every
    /// workflow as it is on disk now and showing the first.
    pub(crate) fn open_workflows_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_factory_view(cx);
        self.schedules_view = None;
        self.show_center_page_section();
        if self.workflows_view.is_none() {
            // Watched before it is listed: a change made while listing
            // still comes as an event.
            let watch = WorkflowsWatch::start(&self.data_dir.join("factory"))
                .inspect_err(|e| log::warn!("cannot watch the workflows for changes: {e}"))
                .ok();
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
                draft_pending: false,
                draft_written: None,
                draft_timer: false,
                watch,
                disk_asked: None,
                disk_kept: None,
                chat: ChatState::default(),
            });
            self.workflows_watch_changes(window, cx);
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
        // What was typed into the workflow shown so far is kept first.
        let unkept = view.flush_draft(&data_dir);
        view.chosen = index.filter(|i| *i < view.sources.len());
        view.menu_open = false;
        view.picker_open = None;
        view.asking = None;
        view.disk_asked = None;
        view.disk_kept = None;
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
        if let Some(why) = unkept {
            self.set_error_note(why);
        }
        self.workflows_build_panel(window, cx);
        self.workflows_chat_follow(window, cx);
        cx.notify();
    }

    /// Select the workflow itself or one of its stages.
    pub(super) fn workflows_select(&mut self, selected: Selection, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn workflows_reload(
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

    /// Show the chosen workflow as the app just wrote it (a chat turn or
    /// its undo; never under unsaved changes): a draft left equal to the
    /// old files would come back as changes over the new ones, so it goes.
    /// Reloaded now, so the page's own write is what the watch then finds.
    pub(super) fn workflows_reload_written(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        let origin = view.chosen.and_then(|i| view.sources.get(i)).map(|s| s.origin.clone());
        view.draft_pending = false;
        if let Some(edit) = view.editing.as_ref() {
            discard_draft(&data_dir, edit);
        }
        let selected = view.selected.clone();
        self.workflows_reload(origin, selected, window, cx);
    }

    /// List every workflow again as it is on disk, the open one left as it
    /// is (its edits, the question asked, the text box typed in) while it is
    /// still listed as the same kind of entry; else as
    /// [`Self::workflows_reload`] shows it. Except under unsaved changes:
    /// then the list is left as it was, the workflow still shown, and
    /// `false` says the page must ask (Reload drops them and lists again;
    /// Keep mine lets Save write the files back).
    #[must_use]
    fn workflows_reload_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let sources = load_workflows(&self.data_dir);
        self.factory.workflows = loaded_workflows(&sources);
        let Some(view) = self.workflows_view.as_mut() else {
            return true;
        };
        let was = view
            .chosen
            .filter(|i| *i < view.sources.len())
            .map(|i| {
                let s = &view.sources[i];
                (s.origin.clone(), s.label.clone(), entry_kind(&view.sources, i))
            });
        // A built-in is told from the others by its name.
        let index = was.as_ref().and_then(|(origin, label, _)| {
            sources
                .iter()
                .position(|s| s.origin == *origin && (*origin != Origin::Builtin || s.label == *label))
        });
        let same = match (index, &was) {
            (Some(i), Some((_, _, kind))) => entry_kind(&sources, i) == *kind,
            (None, None) => true,
            _ => false,
        };
        if same {
            view.sources = sources;
            view.chosen = index;
            view.refresh();
            cx.notify();
        } else if view.editing.as_ref().is_some_and(|e| e.dirty) {
            return false;
        } else {
            view.sources = sources;
            let selected = view.selected.clone();
            self.workflows_show(index, selected, window, cx);
        }
        true
    }

    /// Look for changes on disk while the page is open (see
    /// `workflows_watch`): every `WATCH_TICK`, and a burst that tick to
    /// settle. Ends when the page closes or is opened anew.
    fn workflows_watch_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rx) = self
            .workflows_view
            .as_ref()
            .and_then(|v| v.watch.as_ref())
            .map(|w| w.rx.clone())
        else {
            return;
        };
        cx.spawn_in(window, async move |ws, cx| {
            loop {
                match rx.try_recv() {
                    Ok(first) => {
                        cx.background_executor().timer(WATCH_TICK).await;
                        let paths: Vec<std::path::PathBuf> =
                            std::iter::once(first).chain(rx.try_iter()).collect();
                        if ws
                            .update_in(cx, |ws, window, cx| ws.workflows_disk_changed(&paths, window, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.is_empty() => {
                        cx.background_executor().timer(WATCH_TICK).await;
                        // Still this page's watch: closing the page drops it.
                        let ours = ws.update(cx, |ws, _| {
                            ws.workflows_view
                                .as_ref()
                                .and_then(|v| v.watch.as_ref())
                                .is_some_and(|w| w.rx.same_channel(&rx))
                        });
                        if !matches!(ours, Ok(true)) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    /// Workflow files changed on disk (`paths`, relative to `factory/`):
    /// the open workflow shown as it is now (asked first when it has
    /// unsaved changes), the list read again.
    fn workflows_disk_changed(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data_dir = self.data_dir.clone();
        let Some(view) = self.workflows_view.as_ref() else {
            return;
        };
        let origin = view
            .chosen
            .and_then(|i| view.sources.get(i))
            .map(|s| s.origin.clone());
        let (open_touched, list_touched) = touched(&data_dir.join("factory"), origin.as_ref(), paths);
        let disk_hash = match &origin {
            Some(Origin::Folder(dir) | Origin::Legacy(dir)) if open_touched => {
                read_folder(dir).ok().map(|f| content_hash(&f))
            }
            _ => None,
        };
        let shown_hash = view.editing.as_ref().and_then(|e| e.opened_hash);
        let dirty = view.editing.as_ref().is_some_and(|e| e.dirty);
        let kept = view.disk_kept;
        let ask = match disk_action(shown_hash, disk_hash, dirty, open_touched, list_touched) {
            DiskAction::Ignore => false,
            DiskAction::AskReload => {
                // The list changed too: read it again, the edit left as it is.
                if list_touched {
                    let _ = self.workflows_reload_list(window, cx);
                }
                true
            }
            DiskAction::Reload => {
                // Nothing unsaved, so a draft left equal to the old files
                // would come back as changes over the new ones.
                if let Some(edit) = view.editing.as_ref() {
                    discard_draft(&data_dir, edit);
                }
                let selected = view.selected.clone();
                self.workflows_reload(origin, selected, window, cx);
                false
            }
            DiskAction::ReloadList => !self.workflows_reload_list(window, cx),
        };
        if ask
            && unless_kept(DiskAction::AskReload, disk_hash, kept) == DiskAction::AskReload
            && let Some(view) = self.workflows_view.as_mut()
            // Save's and Delete's questions are left to their answers.
            && !matches!(view.asking, Some(Ask::Overwrite | Ask::Delete))
        {
            view.asking = Some(Ask::ChangedOnDisk);
            view.disk_asked = disk_hash;
            cx.notify();
        }
    }

    /// Apply `op` to the workflow being edited (one of yours only): its
    /// draft is kept (see [`Self::workflows_queue_draft`]) and, as it
    /// changed, its graph and problems worked out again. Returns whether
    /// it changed.
    pub(super) fn workflows_edit(&mut self, op: EditOp, cx: &mut Context<Self>) -> bool {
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
        view.refresh();
        self.workflows_queue_draft(cx);
        cx.notify();
        true
    }

    /// Keep the draft of a change just made: written now, unless one was
    /// written less than `DRAFT_EVERY` (half a second) ago; then a timer writes it when
    /// that is up. Leaving the page or the workflow writes it at once.
    fn workflows_queue_draft(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.draft_pending = true;
        match draft_wait(view.draft_written, std::time::Instant::now()) {
            None => self.flush_workflows_draft(),
            Some(_) if view.draft_timer => {}
            Some(wait) => {
                view.draft_timer = true;
                cx.spawn(async move |ws, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = ws.update(cx, |ws, cx| {
                        if let Some(view) = ws.workflows_view.as_mut() {
                            view.draft_timer = false;
                        }
                        ws.flush_workflows_draft();
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// A change made by a click rather than by typing: applied, the stage
    /// it adds selected, the one it deletes unselected (with a note when the
    /// start moved), and the panel's boxes made afresh.
    pub(super) fn workflows_click(&mut self, op: EditOp, window: &mut Window, cx: &mut Context<Self>) {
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
        // Unless it saves, the draft keeps every change so far.
        let unkept = view.flush_draft(&data_dir);
        let Some(edit) = view.editing.as_ref() else {
            return;
        };
        match save_edit(&origin, edit, overwrite) {
            SaveOutcome::Saved => {
                discard_draft(&data_dir, edit);
                let selected = view.selected.clone();
                self.workflows_reload(Some(origin), selected, window, cx);
                self.set_note(format!("Saved ‘{name}’"));
            }
            SaveOutcome::AskOverwrite => {
                view.asking = Some(Ask::Overwrite);
                if let Some(why) = unkept {
                    self.set_error_note(why);
                }
            }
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
        view.draft_pending = false;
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
        let had_changes = view.editing.as_ref().is_some_and(|e| e.dirty);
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
                let original = bp.name.clone();
                self.workflows_reload(Some(origin), Selection::Workflow, window, cx);
                self.set_note(if had_changes {
                    format!("Copied the saved version of ‘{original}’; its unsaved changes stay on it.")
                } else {
                    format!("Duplicated as ‘{}’", copy.name)
                });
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
                // Gone with it: what was typed since its last draft. A failed
                // delete keeps it, for the next write.
                view.draft_pending = false;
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

    /// Drop the Workflows page, its unsaved edits written to their drafts. `false` when it was not open.
    pub(crate) fn take_workflows_view(&mut self) -> bool {
        self.flush_workflows_draft();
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
        // The list panel shows the list while it is open on Factories.
        let own_list = !factory_list_in_panel(self.prefs.sidebar_open, self.prefs.rail_section);
        div()
            .id("workflows-view")
            .track_focus(&view.focus)
            .flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(hx.bg0)
            .when(own_list, |d| {
                d.child(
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
            })
            .child(
                div()
                    .id("workflows-main")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .child(self.render_workflow(view, hx, window, cx)),
            )
            .children(self.render_workflow_chat(view, hx, cx))
            .into_any_element()
    }

    /// The list: a `WORKFLOWS` heading over a row per entry. The page draws
    /// it, or the list panel while it shows Factories.
    pub(crate) fn render_workflows_list(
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
                    .h(px(40.0))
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

    /// One entry's row: a warning icon for a file that did not load and its
    /// name on one line, its `built-in` tag and note under them.
    fn render_workflows_row(
        &self,
        view: &WorkflowsView,
        row: ListRow,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = view.chosen == Some(row.index);
        let broken = row.kind == EntryKind::Broken;
        let builtin = row.kind == EntryKind::Builtin;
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
            .gap_1()
            .pl(px(8.0))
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
                    }),
            )
            .when(builtin || row.note.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .text_xs()
                        .when(builtin, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(hx.border2)
                                    .text_color(hx.tx2)
                                    .child("built-in"),
                            )
                        })
                        .children(row.note.map(|note| {
                            div()
                                .id(gpui::SharedString::from(format!("workflows-row-note-{index}")))
                                .flex_1()
                                .min_w_0()
                                .text_color(if broken { hx.amber } else { hx.tx2 })
                                .truncate()
                                .tooltip(tip(note.clone()))
                                .child(note)
                        })),
                )
            })
            .into_any_element()
    }

    /// The width the graph may take: the window less the left rail, the
    /// sidebar, the page's own list (unless the sidebar shows it), the chat
    /// column and the graph's margin (the panel is under the graph, not
    /// beside it).
    fn workflows_graph_width(&self, window: &Window) -> f32 {
        let mut w = f32::from(window.viewport_size().width) - super::rail::LEFT_RAIL_W;
        if self.prefs.sidebar_open {
            w -= self.prefs.sidebar_width + SPLITTER_W;
        }
        if let Some(view) = self.workflows_view.as_ref() {
            w -= chat_width(view);
        }
        if !factory_list_in_panel(self.prefs.sidebar_open, self.prefs.rail_section) {
            w -= LIST_W + 1.0;
        }
        w - 2.0 * GRAPH_PAD
    }

    /// The chosen entry: its header and its graph with **+ Stage**, fixed at
    /// the top, then its problems and the selection's details, which scroll;
    /// a broken file, its error.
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
            .size_full()
            .min_h_0()
            // Fixed at their own height: only the details below give way.
            .child(div().flex_none().child(header))
            .children(
                view.asking
                    .map(|ask| div().flex_none().child(self.render_workflow_question(view, ask, hx, cx))),
            );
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
        let width = px(self.workflows_graph_width(window));
        // Drawn at full size, never shrunk: it scrolls sideways instead.
        let geom = graph_geometry(&shown.layout, &[], width, GraphStyle::WORKFLOW, |edge| {
            edge_label(bp, None, edge)
        });
        let height = graph_area_height(f32::from(window.viewport_size().height));
        col = col.child(self.render_workflow_graph(view, bp, shown, &geom, height, hx, cx));
        if view.editing.is_some() {
            col = col.child(
                div().flex_none().px(px(GRAPH_PAD)).pb_2().child(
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
        // The header and graph stay put; the problems and the selection's
        // details scroll under them, with the page's full width.
        col.child(
            div()
                .id("workflows-details")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .border_t_1()
                .border_color(hx.border)
                .child(self.render_workflow_problems(&shown.problems, hx, cx))
                .child(
                    div()
                        .id("workflows-panel")
                        .border_t_1()
                        .border_color(hx.border)
                        .child(div().max_w(px(PANEL_MAX_W)).child(self.render_workflow_panel(view, hx, cx))),
                ),
        )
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
            .py(px(12.0))
            .border_b_1()
            .border_color(hx.border)
            .child(match view.panel.as_ref().and_then(|p| p.editor(TextField::HeaderName)) {
                Some(editor) => div()
                    .id("workflows-name")
                    .w(px(320.0))
                    .min_w_0()
                    .child(
                        task_input("Workflow name", editor, false, None, hx, cx)
                            .h(px(HEADER_H))
                            .px(px(10.0)),
                    )
                    .into_any_element(),
                None => div()
                    .min_w_0()
                    .truncate()
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(name)
                    .into_any_element(),
            })
            .when(dirty, |d| {
                d.child(div().flex_none().text_sm().text_color(hx.amber).child("unsaved changes"))
            })
            .child(div().flex_1())
            .child(
                header_button(fv_button("workflows-discard", "Discard", false, dirty, hx))
                    .tooltip(tip("Drop the unsaved changes"))
                    .on_click(cx.listener(|ws, _, window, cx| ws.workflows_discard(window, cx))),
            )
            .child(
                header_button(fv_button("workflows-save", "Save", true, can_save, hx))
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
        let button = header_button(fv_button("workflows-menu", "⋯", false, true, hx))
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
                .py_1p5()
                .rounded_md()
                .text_sm()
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
            .min_w(px(140.0))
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
        // Drawn over the graph, its top-right under the button's
        // bottom-right (above it when below doesn't fit).
        col = col.child(crate::workspace::dropdown(list, crate::workspace::DropAlign::Right));
        col.into_any_element()
    }

    /// The workflow's graph: its routes on a canvas with their `when` on
    /// hover and their loop labels, a box per stage (dashed when the start
    /// never reaches it, outlined when selected). Clicking a box selects
    /// its stage, clicking around them the workflow. Scrolls sideways when
    /// it does not fit.
    #[allow(clippy::too_many_arguments)]
    fn render_workflow_graph(
        &self,
        view: &WorkflowsView,
        bp: &Blueprint,
        shown: &Shown,
        geom: &GraphGeometry,
        height: f32,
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
                name_px: GraphStyle::WORKFLOW.name_px,
                aria: format!("{stage} stage, {line}"),
                line: Some((line, hx.tx2)),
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
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_h(px(height))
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
            Ask::ChangedOnDisk => (CHANGED_ON_DISK.to_string(), "Reload"),
            Ask::Delete => {
                let name = view
                    .chosen
                    .and_then(|i| view.sources.get(i))
                    .map(|s| s.label.clone())
                    .unwrap_or_default();
                (delete_question(&name), "Delete")
            }
        };
        let no = if ask == Ask::ChangedOnDisk { "Keep mine" } else { "Cancel" };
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
                fv_button("workflows-question-cancel", no, false, true, hx).on_click(cx.listener(
                    move |ws, _, _, cx| {
                        if let Some(view) = ws.workflows_view.as_mut() {
                            // Keep mine: not asked again about these files;
                            // Save still asks before overwriting them.
                            if ask == Ask::ChangedOnDisk && view.asking == Some(ask) {
                                view.disk_kept = Some(view.disk_asked);
                            }
                            view.asking = None;
                        }
                        cx.notify();
                    },
                )),
            )
            .child(
                fv_button("workflows-question-yes", yes, true, true, hx)
                    .when(ask == Ask::Delete, |d| d.border_color(hx.red).text_color(hx.red))
                    .when(ask == Ask::ChangedOnDisk, |d| d.tooltip(tip("Drops your unsaved changes")))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        // Only while the question is still up.
                        if ws.workflows_view.as_ref().and_then(|v| v.asking) != Some(ask) {
                            return;
                        }
                        match ask {
                            Ask::Overwrite => ws.workflows_save(true, window, cx),
                            Ask::Delete => ws.workflows_delete(window, cx),
                            Ask::ChangedOnDisk => {
                                // Discard reloads; with nothing unsaved
                                // (saved meanwhile) it does nothing, so
                                // reload here.
                                let dirty = ws
                                    .workflows_view
                                    .as_ref()
                                    .and_then(|v| v.editing.as_ref())
                                    .is_some_and(|e| e.dirty);
                                if dirty {
                                    ws.workflows_discard(window, cx);
                                } else if let Some(view) = ws.workflows_view.as_ref() {
                                    let origin = view
                                        .chosen
                                        .and_then(|i| view.sources.get(i))
                                        .map(|s| s.origin.clone());
                                    let selected = view.selected.clone();
                                    ws.workflows_reload(origin, selected, window, cx);
                                }
                            }
                        }
                    })),
            )
            .into_any_element()
    }
}

/// One of the header's buttons, as tall as its name box.
fn header_button(button: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    button.flex().items_center().h(px(HEADER_H)).px_3().text_sm()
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
    fn the_graph_area_is_260_tall_and_more_in_a_tall_window() {
        assert_eq!(graph_area_height(500.0), 260.0);
        assert_eq!(graph_area_height(650.0), 260.0);
        assert_eq!(graph_area_height(1000.0), 400.0);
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
    fn a_folder_windows_reserves_blocks_save() {
        let sources = vec![yours("aux", "Mine"), yours("mine", "Other")];
        let p = shown_problems(&named("Mine"), &sources, 0);
        assert_eq!(p.errors.len(), 1, "{p:?}");
        assert_eq!(p.errors[0].text, "‘aux’ is a reserved file name on Windows");
        assert!(!save_enabled(EntryKind::Yours, &p));
        assert!(shown_problems(&named("Other"), &sources, 1).errors.is_empty());
    }

    #[test]
    fn a_bad_field_name_blocks_save() {
        let sources = vec![yours("a", "Mine")];
        let mut bp = named("Mine");
        assert!(shown_problems(&bp, &sources, 0).errors.is_empty());
        // A later row with a bad name would read back as the row above's
        // description: the factory's problems make it an error.
        bp.stages.get_mut("triage").unwrap().outputs[1].name = "Complexity".into();
        let p = shown_problems(&bp, &sources, 0);
        assert_eq!(p.errors.len(), 1, "{p:?}");
        assert_eq!(p.errors[0].stage.as_deref(), Some("triage"));
        assert!(p.errors[0].text.contains("Complexity:"), "{}", p.errors[0].text);
        assert!(!save_enabled(EntryKind::Yours, &p));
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
        assert_eq!(
            names(&sources, 2),
            ["Autonomous Request to PR", "Report", "Request to PR", "Request to Ready PR"]
        );
        assert!(shown_problems(&named("Mine"), &sources, 2).errors.is_empty());
        // The replaced one still sees the later one's name.
        assert!(names(&sources, 1).contains(&"Mine".to_string()));
        // Yours named like a built-in replaces it: that name is its own.
        let sources = vec![builtin("Request to Ready PR"), yours("my-pr", "Request to PR")];
        assert_eq!(
            names(&sources, 1),
            ["Autonomous Request to PR", "Report", "Request to Ready PR"]
        );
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
