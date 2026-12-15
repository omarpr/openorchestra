//! Root view — three-column shell styled to `docs/harness-ui/Harness.dc.html`.
//!
//! The app keeps its state in `~/.openorchestra/` (registry + the list of
//! project roots), independent of where it was launched — so a Finder-launched
//! `.app` (cwd `/`) still works. Projects are added via a native directory
//! picker; when none are open the app shows an empty state. Sidebar cards, the diff panel,
//! per-worktree tabs, create/rename/avatar, right-click menu, live PR/CI +
//! agent badges, and tool-status chips are all here.
//!
//! Selection is by id and resolves to `None` when no project is open, so nothing
//! can index an empty repo list.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, EntityId, FocusHandle, Focusable, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PathPromptOptions, Pixels, Render, Rgba, Styled, Window, div, prelude::*, px, rgb, rgba, svg,
};

use editor::Editor;

use agent_runtime::{AgentKind, AgentSignal, AgentState, Bus, StatusFileSource, WaitFidelity};
use forge::{BranchStatus, CheckStatus, ForgeUpdate, GhCli, Poller, PollerConfig};
use worktrees::{
    Change, CreateTaskMember, CreateTaskRequest, GitWorktrees, HookEnv, HookScriptPhase,
    HooksConfig, Manager, Registry, ScriptPair, SystemRunner, TaskHooks, TaskStore, clear_hooks,
    create_task, ensure_hook_script, local_hooks_base, task_name_slug,
    visible_setup_shell_line, write_task_agent_context, write_task_brief,
    write_visible_setup_runner,
};

use crate::data::{UnifiedDiff, WorkspaceData, compute_diff};
use crate::review_overview::models::ModelCatalog;
use crate::review_overview::{
    ReadingStep, ReviewCli, ReviewFollowup, ReviewPreferences, ReviewRun, StoredReviewOverview,
};
use crate::terminal_pane::TerminalPane;
use crate::theme::{HarnessTheme, theme, tint};

const SWATCHES: [u32; 8] = [
    0x5b9bff, 0x4ec26b, 0xa877f5, 0xe0a83b, 0xf0616d, 0x22b8cf, 0xf27bb0, 0x8b93a0,
];
/// Which pane of Settings is showing.
///
/// One page had grown to five topics and 900 lines of builder; a rail turns
/// "scroll until you recognise it" into "pick the thing you came for", and gives
/// Notifications somewhere to exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsSection {
    General,
    Appearance,
    Editor,
    Diff,
    Agents,
    Factory,
    Environments,
    Notifications,
    Remote,
    Shortcuts,
}

impl SettingsSection {
    pub(crate) const ALL: [SettingsSection; 10] = [
        SettingsSection::General,
        SettingsSection::Appearance,
        SettingsSection::Editor,
        SettingsSection::Diff,
        SettingsSection::Agents,
        SettingsSection::Factory,
        SettingsSection::Environments,
        SettingsSection::Notifications,
        SettingsSection::Remote,
        SettingsSection::Shortcuts,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            SettingsSection::General => "General",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::Editor => "Editor",
            // The pane holds Review location, diff layout and Review
            // Overview: named for the panel it configures.
            SettingsSection::Diff => "Review",
            SettingsSection::Agents => "Agents",
            SettingsSection::Factory => "Factory",
            // The machine environments run on (task environments M5). Not
            // Remote, which is the phone remote control.
            SettingsSection::Environments => "Environments",
            SettingsSection::Notifications => "Notifications",
            SettingsSection::Remote => "Remote",
            SettingsSection::Shortcuts => "Shortcuts",
        }
    }

    fn focus_id(self) -> gpui::ElementId {
        format!("settings-nav-{}", self.label()).into()
    }
}

/// One line of the rendered diff body.
#[derive(Clone, Copy)]
pub(crate) enum BodyItem {
    /// An index into the file's parsed rows.
    Row(usize),
    /// One side-by-side line, in split view.
    Split(SplitRow),
    /// A review note, pinned under the line it annotates.
    Note(u32),
    /// The tail marker: how many lines the cap dropped.
    Truncated(usize),
}

const DIFF_ADD_TX: u32 = 0x7fdd97;
const DIFF_DEL_TX: u32 = 0xf2868f;

/// A file's diff body in the row cache.
///
/// `Fetching` is inserted synchronously, the instant a fetch is spawned, and is
/// what makes the request idempotent: rendering is re-entered many times while
/// a `git diff` is in flight, and each of those frames would otherwise start
/// its own.
pub(crate) enum FileRows {
    Fetching,
    Ready(std::sync::Arc<Vec<DiffRow>>),
}

/// What a tab can hold. Tab sets are per worktree and fully dynamic (§3.4):
/// a worktree can carry any number of terminals, file editors, and chats.
///
/// File buffers live in a per-worktree **service** Zed `Workspace` (not itself a
/// tab). Opening a file or git diff promotes that pane item into a harness tab.
enum TabContent {
    Terminal(Entity<TerminalPane>),
    /// A buffer / solo-diff / search item from the service Workspace.
    File {
        item_id: EntityId,
        /// Italic preview tab — replaced by the next single-click open.
        preview: bool,
    },
    /// Native agent chat over pi's RPC mode (M8, §4.2–4.3).
    Chat(Entity<crate::chat_pane::ChatPane>),
    /// The full editor ("IDE") tab: a complete zed workspace with its own file
    /// tree and Git docks, tab bar and status bar, over the same project as the
    /// tools panel. The other way to edit, alongside per-file tabs.
    Editor(Entity<::workspace::Workspace>),
    /// The diff review surface, when `DiffLocation::Tab` puts it in the center.
    ///
    /// A UNIT variant, unlike the other three: the diff, the review notes, and
    /// the expand/selection state all live on `HarnessWorkspace` already and are
    /// resolved per worktree. Giving the tab its own entity would create a
    /// second copy that could disagree with the dock's.
    Diff,
    ReviewOverview(OverviewTab),
    /// An in-app web page. The pane owns the URL and title; the tab's
    /// `title` mirrors its label (`BrowserPane::label`) for the strip.
    Browser(Entity<crate::browser_pane::BrowserPane>),
    /// A factory task's run, shown in place: a marker, like `Diff`. The run
    /// pane it draws lives on the workspace (`task_run_panes`, by task id).
    /// Pinned first in the strip and never saved: it is derived from the
    /// task having a run (see `HarnessWorkspace::ensure_factory_tab`).
    Factory,
}

#[derive(Default)]
struct OverviewTab {
    preferences: ReviewPreferences,
    status: OverviewStatus,
    last_report: Option<Arc<StoredReviewOverview>>,
    reading_steps: Vec<ReadingStep>,
    /// The step whose file was opened most recently from the reading-order path.
    last_reading_step: Option<usize>,
}

#[derive(Default)]
enum OverviewStatus {
    #[default]
    Waiting,
    Cancelled,
    Running(ReviewRun),
    Ready {
        markdown: Entity<markdown::Markdown>,
        saved: Arc<StoredReviewOverview>,
    },
    Failed(String),
}

/// What to open, before the entity exists.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TabKind {
    /// A plain `$SHELL`. What a worktree opens with.
    Shell,
    /// A specific agent CLI (§4.5) — any of the five, not only the
    /// worktree's recorded default.
    Agent(AgentKind),
    Chat,
    /// The diff review surface as a center tab (`DiffLocation::Tab`).
    Diff,
    ReviewOverview,
    /// The full editor (IDE) tab — one per worktree.
    Editor,
    /// An in-app web page tab, e.g. a dev server preview.
    Browser,
}

/// The requirements screen's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreflightTab {
    /// What the app needs, and what each missing piece costs.
    Requirements,
    /// Every agent CLI it drives, with install commands.
    Agents,
}

/// The tab being dragged, and the pane set it came from.
///
/// Carries the worktree key so a drop can refuse a tab from somewhere else: tab
/// sets are per worktree, and a terminal tab holds a pty spawned in that
/// worktree's directory. Moving one across would leave a running agent pointed
/// at a tree it was never started in.
pub(crate) struct DraggedTab {
    key: String,
    id: u64,
}

/// `items` with `dragged` moved to `onto`'s position. Unknown or identical
/// items leave the order untouched. Used for tabs (ids) and projects (roots).
fn reordered<T: PartialEq + Clone>(items: &[T], dragged: T, onto: T) -> Vec<T> {
    let mut out = items.to_vec();
    if dragged == onto {
        return out;
    }
    let (Some(from), Some(to)) = (
        out.iter().position(|i| *i == dragged),
        out.iter().position(|i| *i == onto),
    ) else {
        return out;
    };
    let item = out.remove(from);
    out.insert(to, item);
    out
}

/// The list a reorder applies to: the copy on disk now, since the other
/// build (Dev and the installed release share ~/.openorchestra) may have
/// added or removed entries since this one loaded. An empty disk copy
/// (missing or unreadable file) while this build has entries falls back to
/// this build's list, so a reorder never empties it.
fn reorder_base<T: Clone>(disk: Vec<T>, current: &[T]) -> Vec<T> {
    if disk.is_empty() {
        current.to_vec()
    } else {
        disk
    }
}

/// Reorder panel geometry at the default 16 px rem: its width, a row's
/// height (text + padding + gap; at least the 22 px grip box), and the
/// title, sort choice, its note, Done button and padding around the list.
const REORDER_PANEL_W: f32 = 240.0;
const REORDER_ROW_H: f32 = 32.0;
const REORDER_PANEL_CHROME_H: f32 = 136.0;
const REORDER_PANEL_MARGIN: f32 = 8.0;

/// Where the reorder panel goes for a click-derived `origin` (x, y): moved
/// so the whole panel — title, the list (capped at `list_max_h`) and Done —
/// stays inside the window, at least a margin from each edge. Heights grow
/// with the UI font size (`rem`, px); they never shrink below the 16 px
/// sizes, since parts of a row are fixed px. A window too small for the
/// panel pins it to the top-left margin.
fn reorder_panel_origin(
    origin: (f32, f32),
    window: (f32, f32),
    rows: usize,
    list_max_h: f32,
    rem: f32,
) -> (f32, f32) {
    let m = REORDER_PANEL_MARGIN;
    let scale = (rem / 16.0).max(1.0);
    let panel_h =
        (rows as f32 * REORDER_ROW_H * scale).min(list_max_h) + REORDER_PANEL_CHROME_H * scale;
    let x = origin.0.min(window.0 - REORDER_PANEL_W - m).max(m);
    let y = origin.1.min(window.1 - panel_h - m).max(m);
    (x, y)
}

/// Whether `a` and `b` hold the same items, ignoring order.
fn same_members<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

/// Move task `dragged` to `onto`'s position in the task list on disk (see
/// [`reorder_base`]), save it, and return the store as saved. `Ok(None)` when
/// nothing changed (same or unknown ids). An unreadable file is an error and
/// is left untouched rather than overwritten.
fn move_task_on_disk(
    current: &TaskStore,
    dragged: &str,
    onto: &str,
) -> std::io::Result<Option<TaskStore>> {
    let mut fresh = TaskStore::load(current.path())?;
    if fresh.tasks().is_empty() {
        fresh = current.clone();
    }
    if !fresh.move_task(dragged, onto) {
        return Ok(None);
    }
    fresh.save()?;
    Ok(Some(fresh))
}

/// Which sidebar list a reorder panel (and a row dragged in it) belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReorderList {
    Projects,
    Tasks,
}

/// An agent row being dragged in Settings › Agents: its catalog key.
pub(crate) struct DraggedAgentRow {
    key: String,
}

/// A row being dragged in a reorder panel: its list, the project name or
/// task id that identifies it and, in the grouped Tasks list, its group
/// (a row drops only onto a row of its own group).
pub(crate) struct DraggedReorderRow {
    list: ReorderList,
    key: String,
    group: Option<task_groups::GroupKey>,
}

/// `items` with `item` swapped with its neighbour above (`up`) or below.
/// At the edge, or for an unknown item, the order is unchanged.
fn shifted<T: PartialEq + Clone>(items: &[T], item: &T, up: bool) -> Vec<T> {
    let mut out = items.to_vec();
    let Some(i) = out.iter().position(|x| x == item) else {
        return out;
    };
    let j = if up {
        i.checked_sub(1)
    } else {
        Some(i + 1).filter(|j| *j < out.len())
    };
    if let Some(j) = j {
        out.swap(i, j);
    }
    out
}

pub(crate) struct Tab {
    /// When this tab hosts an agent CLI, its kind — the tab strip renders the
    /// agent's colored mark so five agent tabs stay tellable at a glance.
    agent: Option<AgentKind>,
    /// Stable per-pane-set id, so closing a tab cannot renumber the others out
    /// from under a click handler.
    id: u64,
    title: String,
    content: TabContent,
}

impl Tab {
    /// Classify this tab for persistence (`panes_state`). `TabContent` holds
    /// live entities that can't be matched by kind ergonomically at the call
    /// site, so `save_panes` goes through this instead. `cx` reads a browser
    /// tab's URL and title from its pane.
    fn kind_tag(&self, cx: &App) -> Option<crate::panes_state::TabRecordKind> {
        use crate::panes_state::TabRecordKind as K;
        if !self.persisted() {
            return None;
        }
        Some(match &self.content {
            TabContent::Browser(pane) => {
                let pane = pane.read(cx);
                K::Browser {
                    url: pane.url().unwrap_or_default().to_string(),
                    title: pane.title().map(str::to_string),
                }
            }
            // Turned away by `persisted` above; listed for the match.
            TabContent::File { .. } | TabContent::Factory => return None,
            TabContent::ReviewOverview(overview) => K::ReviewOverview(overview.last_report.clone()),
            TabContent::Chat(_) => K::Chat,
            TabContent::Diff => K::Diff,
            TabContent::Editor(_) => K::Editor,
            TabContent::Terminal(_) => match &self.agent {
                Some(a) => K::Agent(a.clone()),
                None => K::Shell,
            },
        })
    }

    /// Whether `save_panes` records this tab. File tabs belong to zed's
    /// service workspace; the Factory tab is derived from the task's run, so
    /// panes.json never holds a kind older builds sharing it can't read.
    fn persisted(&self) -> bool {
        !matches!(self.content, TabContent::File { .. } | TabContent::Factory)
    }

    /// The pinned Factory tab: first in its strip, never closed or dragged.
    pub(crate) fn pinned(&self) -> bool {
        matches!(self.content, TabContent::Factory)
    }

    /// This tab as `save_panes` records it; `None` for tabs never saved.
    fn record(&self, cx: &App) -> Option<crate::panes_state::TabRecord> {
        Some(crate::panes_state::TabRecord {
            id: self.id,
            kind: self.kind_tag(cx)?,
            title: self.title.clone(),
        })
    }
}

/// Prefix on a notification's navigation id that names a project's main
/// checkout rather than a registry worktree (see `alert_target`).
pub(crate) const MAIN_NAV_PREFIX: &str = "main:";

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Selection {
    /// Projects foot — main checkout.
    Main(String),
    /// Legacy single worktree id (still used when resolving members).
    Worktree(String),
    /// Task-centric selection. `member_id` is the focused member worktree id —
    /// agent, shell, and editor all use that member's worktree (home when `None`).
    Task {
        task_id: String,
        member_id: Option<String>,
    },
}

/// What an active inline edit targets. The text itself lives in the backing
/// `Editor` (full caret/selection/clipboard editing), not here — this only
/// carries which thing is being edited so the commit knows where to write.
#[derive(Clone)]
pub(crate) enum EditKind {
    /// Rename worktree or task `id`.
    Rename(String),
    /// Edit an agent's launch command in settings (kind string).
    AgentCmd(String),
    /// Name a new custom agent in settings. Commit inserts a custom
    /// `AgentPref` keyed by the entered slug.
    NewAgent,
    /// Settings → Remote's HTTPS port.
    RemotePort,
    /// Settings → Factory → Linear's factory label.
    LinearLabel,
    /// Task `id`'s avatar: the editor holds its initials, and its colour is
    /// picked beside it (see `render_avatar_popover`).
    Avatar(String),
}

/// An inline edit in progress: what it targets, and the single-line `Editor`
/// backing it. Replacing the old hand-rolled append-only field, this brings
/// real text editing — caret motion, selection, ⌘A/C/V/X, IME.
struct ActiveEdit {
    kind: EditKind,
    editor: Entity<Editor>,
    /// What keeps the editor's text in shape as it is typed (an avatar's
    /// two characters); dropped with the edit.
    _limit: Option<gpui::Subscription>,
}

/// Centered "New task" dialog: name, brief, optional branch, project members.
struct NewTaskDialog {
    focus: ui::ModalFocus,
    name: Entity<Editor>,
    name_required: bool,
    /// Why the typed name was refused (a worktree of the project already has
    /// it), shown under the Name field of the still-open form; cleared as
    /// the name is edited.
    name_refusal: Option<String>,
    /// Multi-line initial prompt injected into agent context on launch.
    brief: Entity<Editor>,
    branch: Entity<Editor>,
    /// Last auto-branch string pushed into the branch field's placeholder, so
    /// we only call `set_placeholder_text` when the name's slug changes.
    auto_branch_shown: String,
    /// Refreshes the form's accessible values and auto-branch placeholder.
    _field_subs: [gpui::Subscription; 3],
    /// `Some(repo)` when opened from a PROJECTS row's `+`: the dialog is a
    /// "New worktree" form for that one project — name and branch only (no
    /// member picker, brief, ticket or factory run), worktree wording. It
    /// makes a plain worktree with no task, listed under the project.
    worktree_for: Option<String>,
    /// "Run as factory" is ticked: the new task starts a factory run on its
    /// brief. Only acted on while the dialog offers it (one project, a
    /// supported default agent).
    factory: bool,
    /// Submitted as a factory run with an empty brief.
    factory_brief_required: bool,
    /// The factory workflow the run follows, by name: one of the listed
    /// workflows, picked under "Run as factory".
    workflow: String,
    /// Why the last submit could not start that workflow (a stage's agent
    /// missing or launched by a custom command); nothing was created.
    factory_refusal: Option<String>,
    /// Per stage, "Ask me before moving on" for this one run. Preset from the
    /// chosen workflow whenever "Run as factory" is on or another workflow is
    /// picked; empty while it is off.
    approvals: std::collections::BTreeMap<String, bool>,
    /// Who reviews the factory run, for a workflow with a review stage:
    /// `None` the workflow's other agent, `same` the task's own, else an
    /// agent by name ([`factory::review_agent_options`]).
    review_agent: Option<String>,
    /// The agent the factory run's task runs on, picked on the workflow
    /// step; `None` the default agent, as a task otherwise gets. A workflow
    /// whose stages all name their agent ignores it.
    primary_agent: Option<AgentKind>,
    /// The screen shown: a factory run picks its workflow on a second one.
    step: factory::NewTaskStep,
    /// Images dropped or pasted into the Brief, saved with the task on
    /// Create.
    brief_images: Vec<BriefImage>,
    /// Why the last dropped or pasted files were refused, one line each.
    brief_image_notes: Vec<String>,
    /// Images pasted so far, numbering their `pasted-<n>` names.
    pasted_images: usize,
    /// The Linear ticket picker's search box; its results are on
    /// [`linear::LinearState`].
    ticket_query: Entity<Editor>,
    _ticket_sub: gpui::Subscription,
    /// The Linear ticket picked, attached to the task on Create.
    picked: Option<linear::PickedTicket>,
    /// The dropdown whose list is open (Projects, Workflow, Agent, Review
    /// agent).
    menu: Option<NewTaskMenu>,
    /// Where the last press on a dropdown's box was: the open list's
    /// click-outside close skips it, so that press toggles the list instead.
    menu_press: Option<gpui::Point<Pixels>>,
    /// The row of the open list the keyboard highlight is on.
    menu_highlight: usize,
}

/// A dropdown of the New Task dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewTaskMenu {
    Projects,
    Workflow,
    Agent,
    ReviewAgent,
}

/// An image in the New Task Brief, with its thumbnail built once.
struct BriefImage {
    attachment: worktrees::Attachment,
    thumb: gpui::ImageSource,
}

/// Steps in the post-create "start agents" guide for multi-member tasks.
enum StartSpecialistsStep {
    /// Single yes/no: open an agent in every member project?
    AskOpenAll,
    /// Which enabled agent to launch everywhere.
    PickAgent { selected: AgentKind },
}

/// After creating a multi-member task, guide opening agents across projects.
struct StartSpecialistsDialog {
    task_id: String,
    step: StartSpecialistsStep,
}

/// Live A2A broker for one openOrchestra task (multi-member only).
struct TaskBrokerInfo {
    handle: a2a_broker::BrokerHandle,
}

/// Which splitter is currently being dragged (§3.4: panels are resizable).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Drag {
    /// Left worktree sidebar width.
    Sidebar,
    /// Right diff panel width. Grows leftward, so the delta is negated.
    DiffPanel,
    /// File-list column width inside the two-pane diff surface.
    DiffList,
}

/// A splitter drag in progress.
///
/// Tracked as a start position plus a start value rather than reading absolute
/// coordinates, so a handle does not need to know where it sits in the layout
/// and the pointer can drift off the 6px handle mid-drag without losing it.
#[derive(Clone, Copy)]
struct DragState {
    target: Drag,
    start: Pixels,
    start_value: f32,
}

/// An in-progress inline comment, plus where to anchor its popover.
#[derive(Clone)]
pub(crate) struct CommentDraft {
    file: String,
    line: u32,
    /// The single-line editor holding the draft comment text.
    editor: Entity<Editor>,
    /// Window coordinates of the gutter cell that opened it.
    at: gpui::Point<Pixels>,
}

/// What the diff panel measures against.
///
/// Both options end at the working tree; they differ in where the range starts.
/// The panel used to hard-code the second one, which meant a task's own commits
/// were mixed in with its uncommitted edits and nothing on screen said so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiffBase {
    /// `HEAD` → working tree: what you have changed and not committed.
    #[default]
    Uncommitted,
    /// Merge-base with the repo's default branch → working tree: everything
    /// this branch changes, which is what a PR would show.
    DefaultBranch,
}

impl DiffBase {
    /// Menu label. `compare_ref` names the real ref rather than a fixed
    /// "main", so a repo with no remote reads `vs master`, not `vs
    /// origin/master`.
    pub(crate) fn label(self, compare_ref: &str) -> String {
        match self {
            Self::Uncommitted => "Uncommitted".to_string(),
            Self::DefaultBranch => format!("vs {compare_ref}"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct CardMenu {
    id: Option<String>,
    pr: Option<(u64, String)>,
    /// What **Merge pull request** acts on: set only on a task's row, a
    /// task member's row, or a project's plain worktree's row whose PR is
    /// open or draft.
    merge: Option<MergeTarget>,
    x: Pixels,
    y: Pixels,
}

/// The right-click menu on a failed run's row in the Factory page list
/// (`ui/factory_list.rs`): the run and where it opened.
#[derive(Clone)]
pub(crate) struct FactoryRowMenu {
    run_id: String,
    x: Pixels,
    y: Pixels,
}

/// The task member (or plain worktree: `task_id` is its scope) a row
/// menu's **Merge pull request** would merge.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MergeTarget {
    task_id: String,
    worktree_id: String,
    number: u64,
    url: String,
    draft: bool,
}

/// The open "merge this pull request?" dialog.
pub(crate) struct MergeDialog {
    task_id: String,
    worktree_id: String,
    /// The member's repo root, where `gh` runs.
    repo_dir: PathBuf,
    number: u64,
    url: String,
    draft: bool,
    /// The watcher's pending news says the PR conflicts with its base.
    conflicting: bool,
    /// The repository's allowed merge methods, once `gh` answered (or why
    /// it could not). Given only together with [`Self::head`].
    methods: Option<Result<forge::MergeMethods, String>>,
    /// The PR's head commit, read when the dialog opened: the merge is
    /// pinned to it, so a PR that changed since is not merged.
    head: Option<String>,
    chosen: Option<forge::MergeMethod>,
    /// `gh`'s error from the last merge, shown as is.
    error: Option<String>,
    /// What the merge `gh` accepted turned out to be. Whether one is
    /// running is `HarnessWorkspace::merging_prs`, which outlives the
    /// dialog.
    done: Option<forge::MergeOutcome>,
}

/// A pending "you tried to edit a diff line — where should it open?" question.
pub(crate) struct EditPrompt {
    file: String,
    /// The working-file line to land on, or `None` when the row was a deletion
    /// with nothing after it to land on.
    line: Option<u32>,
}

/// State of the "keep or close your terminals?" prompt shown on quit.
pub(crate) struct ClosePrompt {
    /// The "remember my choice" checkbox — when set, the chosen action is
    /// persisted to `Prefs::close_terminals_on_exit` so the prompt is skipped
    /// next time.
    remember: bool,
    /// How many live openOrchestra tmux sessions the choice affects, shown so
    /// "close" isn't a blind action.
    session_count: usize,
}

struct PaneSet {
    tabs: Vec<Tab>,
    /// Id of the active tab, not an index — indices shift when a tab closes.
    active: u64,
    /// Monotonic counter, bumped on every touch, for LRU eviction (M5b).
    last_used: u64,
}

impl PaneSet {
    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == self.active)
    }

    /// Put `tab` just after the active tab (at the end when none is
    /// active) and make it active.
    fn insert_after_active(&mut self, tab: Tab) {
        let at = self
            .tabs
            .iter()
            .position(|t| t.id == self.active)
            .map_or(self.tabs.len(), |i| i + 1);
        self.active = tab.id;
        self.tabs.insert(at, tab);
    }

    fn remove_tab_at(&mut self, index: usize) {
        if self.tabs.remove(index).id == self.active {
            self.active = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.last())
                .map_or(0, |tab| tab.id);
        }
    }

    fn has_factory_tab(&self) -> bool {
        self.tabs.iter().any(Tab::pinned)
    }

    /// Put a Factory tab with id `id` first, unless the set has one. It
    /// becomes active only when `activate` says so or the set shows no tab;
    /// otherwise the tab on screen (a restored one, say) stays. Returns
    /// whether it added one.
    fn add_factory_tab(&mut self, id: u64, activate: bool) -> bool {
        if self.has_factory_tab() {
            return false;
        }
        if activate || self.active_tab().is_none() {
            self.active = id;
        }
        self.tabs.insert(
            0,
            Tab {
                agent: None,
                id,
                title: "Factory".to_string(),
                content: TabContent::Factory,
            },
        );
        true
    }

    /// The order after dropping tab `dragged` onto tab `onto` (`dragged`
    /// takes `onto`'s place), with the pinned tabs left first: a pinned tab
    /// doesn't move, and nothing lands before one.
    fn dropped_order(&self, dragged: u64, onto: u64) -> Vec<u64> {
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        if self.tabs.iter().any(|t| t.id == dragged && t.pinned()) {
            return ids;
        }
        let mut order = reordered(&ids, dragged, onto);
        if let Some(at) = order.iter().position(|i| *i == dragged) {
            let to = clamp_drop_index(self, at);
            let id = order.remove(at);
            order.insert(to, id);
        }
        order
    }
}

/// How many pinned tabs lead `pane`'s strip: 1 with a Factory tab, else 0.
fn pinned_count(pane: &PaneSet) -> usize {
    pane.tabs.iter().take_while(|t| t.pinned()).count()
}

/// Index `to` for a tab moved or inserted into `pane`, kept after its pinned
/// tabs.
fn clamp_drop_index(pane: &PaneSet, to: usize) -> usize {
    to.max(pinned_count(pane))
}

/// How many worktree pane sets stay live at once.
///
/// Each holds a pty running a real agent process, so an uncapped cache means a
/// long day's work leaves a dozen agents resident, all burning tokens on
/// nothing. Evicting drops the pty and the process with it; reselecting the
/// worktree spawns a fresh one. Sized so ordinary back-and-forth between a few
/// tasks never evicts.
const MAX_LIVE_PANES: usize = 6;

pub(crate) struct Resolved {
    key: String,
    /// Agent / shell cwd — the focused task member (or main / single worktree).
    path: PathBuf,
    /// Editor project root — same as `path` for task members (per-context tabs).
    editor_path: PathBuf,
    /// Which agent this entry runs, or `None` for the read-only `main`
    /// checkout, which gets a plain shell (D8).
    agent_kind: Option<AgentKind>,
    compare_ref: String,
    branch: String,
    /// When set, DIFF is the unified multi-member changeset for this task.
    task_id: Option<String>,
}

pub struct HarnessWorkspace {
    manager: Manager<SystemRunner>,
    task_store: TaskStore,
    /// `~/.openorchestra` — hooks, tasks scripts, etc.
    data_dir: PathBuf,
    data: WorkspaceData,
    repo_roots: Vec<PathBuf>,
    repos_path: PathBuf,
    selection: Selection,
    panes: HashMap<String, PaneSet>,
    /// Per-worktree hosted Zed Workspace used by Files/Git tools and as the
    /// engine behind file harness tabs. Not itself a user-facing tab.
    service_workspaces: HashMap<String, Entity<::workspace::Workspace>>,
    /// Per-worktree full-editor workspaces (the Editor tab), keyed like
    /// `service_workspaces` and sharing that workspace's project.
    ide_workspaces: HashMap<String, Entity<::workspace::Workspace>>,
    /// Watches the open ⌘P finder for its dismissal so focus can be handed
    /// back (see `watch_finder_dismiss`). Replaced on every open: zed keeps
    /// the finder entity alive to reopen it, so accumulating subscriptions
    /// would fire once per past open.
    finder_dismiss_sub: Option<gpui::Subscription>,
    /// A liveness probe (`ps` + tmux) is in flight; don't stack another.
    liveness_pending: bool,
    /// Where the last preview file tab sat when zed closed it, as
    /// `(worktree key, index)`. Zed replaces a preview by removing the old
    /// item *before* adding the new one, so by the time the new preview
    /// arrives its predecessor is already gone; this keeps the slot so the
    /// new tab lands where the old one was instead of at the end.
    preview_slot: Option<(String, usize, std::time::Instant)>,
    /// Horizontal scroll of the center tab strip, and the tab it last brought
    /// into view — scrolled only when the active tab *changes*, so a user
    /// scrolling the strip by hand is not snapped back every frame.
    tab_scroll: gpui::ScrollHandle,
    tab_scrolled_to: std::cell::Cell<u64>,
    /// Explorer vs Search inside the Files tools tab (session; not persisted).
    files_sub_tab: FilesSubTab,
    /// Query editor + results for Files → Search. Created lazily.
    project_search: Option<ProjectSearchUi>,
    diff: worktrees::Diff,
    /// Multi-member task changeset (when selection is a Task).
    unified_diff: UnifiedDiff,
    /// Repos included when creating a new task (order: first = default home).
    new_task_repos: Vec<String>,
    /// Home repo for the pending task create (must be in `new_task_repos`).
    new_task_home: String,
    /// Files whose diff is expanded. A set, not a single selection: reviewing
    /// usually means comparing two files, and collapsing one to look at
    /// another loses your place in the first.
    expanded: std::collections::HashSet<String>,
    /// The file whose diff the right column shows, in the two-pane layout.
    ///
    /// Separate from `expanded` on purpose. The accordion needs a SET — reviewing
    /// usually means comparing two files, and collapsing one to open another
    /// loses your place in the first. Two-pane needs exactly ONE. Sharing a
    /// field would have cost the accordion its multi-expand; keeping both means
    /// neither layout has to be reconciled when the other is in use.
    diff_focus: Option<String>,
    /// Changed-files list headings the user collapsed or expanded, keyed by
    /// worktree key and group id (`file_list::Group::id`), so each task keeps
    /// its own. Groups not in the map use their default (`.harness/`
    /// collapsed, directories expanded). In memory only: a restart starts
    /// from the defaults.
    diff_groups: HashMap<String, bool>,
    /// Hunk gaps the user revealed, by worktree key and file key, as the
    /// first hidden line of each. Re-applied whenever the file's rows are
    /// fetched again, and pruned of gaps the new diff no longer has. In
    /// memory only; a gap holding a commented line is revealed anyway.
    expanded_gaps: HashMap<String, std::collections::BTreeSet<u32>>,
    /// Active project-hooks editor context. Drives the Setup/Teardown chrome
    /// above the hosted editor, or the move bar for a project whose scripts
    /// are still in its folder.
    hooks_edit: Option<ui::hooks_move::HooksEdit>,
    /// Projects (by name) whose setup scripts are still in their folder and
    /// in use ([`worktrees::legacy_repo_hooks`]), as the last background
    /// check found. Drives the sidebar notice.
    legacy_hooks: Vec<String>,
    /// Numbers each legacy-scripts check, so an older one's answer is dropped.
    legacy_hooks_check: u64,
    /// **Not now** on the sidebar's move-scripts notice: hidden until the
    /// next launch.
    legacy_notice_hidden: bool,
    /// The Move setup scripts dialog, when open (`ui/hooks_move.rs`).
    hooks_move: Option<ui::hooks_move::HooksMoveDialog>,
    /// Projects (by name) whose scripts are being moved off-thread, from
    /// the dialog or the editor's bar, so neither starts a second move.
    hooks_moving: std::collections::HashSet<String>,
    /// Custom agents whose Status/Hooks options are unfolded in Settings →
    /// Agents, by agent key. In memory only: closed on every launch.
    agent_signal_open: std::collections::HashSet<String>,
    /// Selected diff rows: which file, and an inclusive row range within that
    /// file's body. Scoped per file because indices restart in each body.
    diff_selection: Option<(String, usize, usize)>,
    /// True while dragging a selection.
    diff_selecting: bool,
    /// Inline review comments, keyed by worktree (§3.4).
    review: crate::diff_review::ReviewNotes,
    review_path: PathBuf,
    /// The `(file, line)` currently being commented on, and the draft text.
    comment_draft: Option<CommentDraft>,
    /// First click of the two-click "clear all comments" confirm.
    clearing_review: bool,
    /// The settings screen (⌘, or the gear). Transient, never persisted.
    settings_open: bool,
    settings_focus: ui::ModalFocus,
    /// Tab order inside the "Add a device" dialog over Settings.
    remote_setup_focus: ui::ModalFocus,
    /// The dialog closed itself (a device paired) with no window at hand:
    /// the next Settings render hands the keyboard back to the Remote tab.
    remote_setup_refocus: std::cell::Cell<bool>,
    /// Which Settings pane is showing. Not persisted: reopening Settings should
    /// land where the page starts, not where you happened to leave it.
    settings_section: SettingsSection,
    review_model_catalogs: std::collections::BTreeMap<ReviewCli, ModelCatalog>,
    /// The requirements screen is open. Not dismissible while a Required tool
    /// is missing — see `preflight::blocked`.
    preflight_open: bool,
    /// Last probe result. Re-run by the screen's Re-check button, so installing
    /// a tool does not mean restarting the app.
    preflight: Vec<crate::preflight::Check>,
    /// The fix command last copied from that screen, shown as "Copied".
    preflight_copied: Option<&'static str>,
    /// Every agent CLI the app drives, installed or not (the Agents tab).
    preflight_agents: Vec<crate::preflight::AgentCheck>,
    /// Which tab of that screen is showing. Kept while the app runs, so
    /// reopening it after installing an agent lands back on Agents.
    preflight_tab: PreflightTab,
    /// The conductor pet: message shown, expiry, and which beat of the
    /// two-pose arm cycle it is on.
    /// The always-on conductor (`Prefs::conductor_always_on`): his state,
    /// what he showed last tick, his rendered frames and the accent they were
    /// rendered in, whether his tick loop runs, and a press on him.
    conductor: crate::conductor::Conductor,
    conductor_view: Option<crate::conductor::View>,
    conductor_frames: Option<Vec<Arc<gpui::RenderImage>>>,
    conductor_frames_accent: Option<[f32; 3]>,
    conductor_ticking: bool,
    /// The pointer is over the conductor or his bubble: show it in full.
    conductor_hovered: bool,
    conductor_drag: Option<ui::conductor::ConductorDrag>,
    /// Shared clock for the sidebar's agent indicators (spinner angle, pulse
    /// phase), and whether the loop that repaints them is running.
    anim_clock: std::time::Instant,
    indicator_ticking: bool,
    /// A batch of agent transcripts is being read for their activity.
    activity_reading: bool,
    /// A press on the top bar that becomes a window move once the pointer
    /// moves — deferred so clicks on the bar's own buttons still land.
    titlebar_should_move: bool,
    /// A shortcut row waiting for its new chord (`shortcuts::key_id`).
    rebinding: Option<String>,
    /// Rendered-markdown preview of the selected `.md` file, when the user has
    /// switched to it. Rebuilt on selection, since it snapshots file contents.
    md_preview: Option<(String, Entity<crate::markdown_preview::MarkdownPreview>)>,
    /// Bumped per request so a slow background diff for a since-abandoned
    /// selection can be identified and discarded.
    diff_gen: u64,
    /// A diff is in flight — the panel shows this rather than stale numbers.
    diff_pending: bool,
    /// Monotonic tick for pane LRU ordering.
    pane_clock: u64,
    /// Agent tabs whose terminal or tmux session is still starting.
    pending_agent_launches: std::collections::HashSet<u64>,
    /// Persisted open-tab records for reattaching tmux sessions on reopen.
    panes_state: crate::panes_state::PanesState,
    panes_path: PathBuf,
    /// Whether `tmux` is available; when false, sessions are not persistent.
    has_tmux: bool,
    /// The active inline edit, if any. `Editor`-backed, so it carries its own
    /// focus, caret, and selection — no more hand-rolled caret blink.
    edit: Option<ActiveEdit>,
    /// Centered new-task dialog (description, branch, members).
    new_task: Option<NewTaskDialog>,
    /// The Factory view, drawn in place of the center while set
    /// (`ui/factory_view.rs`). Not persisted.
    factory_view: Option<ui::factory_view::FactoryView>,
    /// The run panes of tasks' Factory tabs, by task id: each the run-scoped
    /// state the Factory page holds for its own pane (`ui/factory_view.rs`).
    /// Not persisted.
    task_run_panes: HashMap<String, ui::factory_view::RunPane>,
    /// The task whose Factory tab was on screen at the last frame
    /// (`sync_factory_tab_shown`): its run pane is the one kept up to date,
    /// and the board refreshes while it is.
    factory_tab_seen: Option<String>,
    /// The board's refresh loop (`ensure_factory_refresh`): one, shared by
    /// the Factory page and the task Factory tab on screen, and none while
    /// neither is. Dropped, and so stopped, once neither is.
    factory_refresh: Option<gpui::Task<()>>,
    /// Runs on the board, not loaded here, whose lease another openOrchestra
    /// instance held when the board was last read with the Factory page or a
    /// task's Factory tab on screen: they get its note and no action.
    factory_locked_elsewhere: std::collections::HashSet<String>,
    /// The Workflows page, drawn in place of the center while set
    /// (`ui/workflows_view.rs`); never at the same time as the Factory
    /// view. Not persisted.
    workflows_view: Option<ui::workflows_view::WorkflowsView>,
    schedules_view: Option<ui::factory_schedules::SchedulesView>,
    /// The Factory view's last chosen run and its runs' drafts, kept while
    /// it is closed.
    factory_drafts: ui::factory_view::FactoryDrafts,
    /// Every run of every single-member task, archived ones included, as
    /// last read from disk: what the Factory view lists and the sidebar's
    /// Factory entry counts. Read once the workspace is built, after every
    /// save of a run, and every few seconds while the view is open.
    factory_board: Vec<factory_board::BoardEntry>,
    /// The board runs' saved workflows, each read once.
    factory_snapshots: factory_board::SnapshotCache,
    /// Archived tasks' board entries, each task's read once.
    factory_archived: factory_board::ArchivedCache,
    /// The board's reads, one at a time off the UI thread (both caches
    /// above go with the one in flight and come back with it).
    factory_load: factory_load::LoadGate,
    /// The sidebar Factory entry's figures, kept until the board or the
    /// day changes.
    factory_summary: std::cell::RefCell<factory_load::SummaryCache>,
    /// This workspace, for a board load to come back to from a caller with
    /// only an `App`.
    factory_handle: gpui::WeakEntity<HarnessWorkspace>,
    /// A run the Factory view was asked to show before the load in flight
    /// put it on the board (a run just started): chosen when it lands.
    factory_wanted: Option<String>,
    /// Guide starting per-member agents after a multi-member task create.
    start_specialists: Option<StartSpecialistsDialog>,
    /// Localhost A2A brokers keyed by openOrchestra task id.
    task_brokers: HashMap<String, TaskBrokerInfo>,
    /// The `oo` hub's token check, shared with every broker (which
    /// authenticates agents by their `oo` token); empty until the hub runs.
    oo_token_slot: a2a::OoTokenSlot,
    /// Inbox deliveries for tmux inject into specialist agents.
    a2a_inbox_tx: crossbeam_channel::Sender<a2a_broker::InboxDelivery>,
    /// Queued inbox messages awaiting a live Agent session (keyed by pane key).
    a2a_pending_inject: HashMap<String, Vec<a2a_broker::InboxMessage>>,
    /// Pane keys whose queued inbox messages wait for their agent's prompt
    /// to be answered; tried again on the `oo` hub's tick.
    a2a_held_panes: std::collections::HashSet<String>,
    /// Pane keys with an inbox message at the typing thread: their next
    /// waits for it, so messages arrive in order.
    a2a_inflight: std::collections::HashSet<String>,
    /// The `oo` hub this app hosts and its host (`oo_hub.rs`), once started.
    oo: Option<oo_hub::OoRuntime>,
    /// Helper spawns waiting for the user's answer, oldest first: the
    /// approval cards (`ui/spawn_card.rs`).
    oo_spawn_requests: Vec<::oo_hub::SpawnRequest>,
    /// The approval card open under its chip: `(task_id, worktree_id)` of
    /// the member row it sits on.
    oo_spawn_card: Option<(String, String)>,
    /// Spawn requests whose answer is on its way to the hub.
    oo_spawn_answering: std::collections::HashSet<String>,
    /// `oo` helper agent tabs, by app tab id (global): the source of
    /// [`Self::oo_hub_tab_id`] for them, saved with their pane's tabs.
    oo_helpers: HashMap<u64, crate::panes_state::HelperMark>,
    /// The Agent activity dialog, when open (`ui/agent_activity.rs`).
    agent_activity: Option<ui::agent_activity::AgentActivity>,
    /// The Factory reader, when open: a stage's text at full height
    /// (`ui/factory_reader.rs`).
    factory_reader: Option<ui::factory_reader::FactoryReader>,
    /// Numbers each Agent activity open, so a read from an earlier open of
    /// the same task never fills a later one.
    agent_activity_opens: u64,
    /// Numbers each Archived list restore check, across opens of the list,
    /// so a check from an earlier open never fills a later one.
    archived_restore_checks: u64,
    /// Tasks whose brief has not yet started their main agent
    /// ([`state::brief_goes_to`]). Set when New Task creates one with a
    /// brief and no factory run; the first agent launched there takes it as
    /// its first turn.
    brief_pending: std::collections::HashSet<String>,
    /// Task pane keys whose agent should be running but is not (computer
    /// restart, agent quit). Refreshed off-thread every few seconds; drives
    /// the STOPPED pill and its Restart.
    missing_agents: std::collections::BTreeSet<String>,
    /// Pane keys where a Restart already tried continuing the conversation;
    /// if the agent is still missing, the next Restart starts it fresh.
    restart_tried: std::collections::HashSet<String>,
    /// One-shot: the next agent command continues its last conversation.
    continue_next_agent: bool,
    /// Recent A2A snapshots and events per task, for the sidebar's
    /// coordinator → repo connector animation.
    a2a_links: ui::sidebar::links::LinkTracker,
    new_target_repo: String,
    menu: Option<CardMenu>,
    /// The ⋯ menu on a project header: repo name and where it opened.
    project_menu: Option<(String, Pixels, Pixels)>,
    /// The open reorder panel (PROJECTS or TASKS header ⇅), and where it opened.
    reorder_panel: Option<(ReorderList, Pixels, Pixels)>,
    /// The top-bar CPU/memory chip's popover (the resource band) is open.
    stats_popover: bool,
    /// Focus target for that popover, so escape reaches it.
    stats_focus: FocusHandle,
    /// Open "new tab" menu, anchored under the `+` in the tab strip.
    tab_menu: Option<Pixels>,
    /// Right-click menu on a Shell/Agent tab: the tab id and where it opened.
    tab_context_menu: Option<(u64, Pixels)>,
    /// Open menu of the strip's `✓ N finished` chip, anchored where it was
    /// clicked.
    folded_tabs_menu: Option<Pixels>,
    /// Right-click menu on a failed run's row in the Factory page list.
    factory_row_menu: Option<FactoryRowMenu>,
    /// Open diff-base menu, anchored under its button in the diff header.
    diff_base_menu: Option<gpui::Point<Pixels>>,
    /// The window is minimized or the app hidden: no browser tab keeps its
    /// native view (see `sync_browser_views`).
    browser_window_hidden: bool,
    /// The pending save after browser URL changes
    /// (`schedule_browser_save`); dropping it cancels it.
    browser_save: Option<gpui::Task<()>>,
    /// Every project's browsing history, shared with the browser tabs
    /// (`~/.openorchestra/browser-history`).
    browser_history: Entity<crate::browser_pane::BrowserHistory>,
    /// A blank browser tab was on screen at the last `sync_browser_views`:
    /// it lists the task's servers, so Ports samples meanwhile.
    blank_browser_shown: bool,
    /// The quit confirmation is open (keep vs. close terminals). Present only
    /// while the user is deciding; carries the "remember my choice" checkbox.
    close_prompt: Option<ClosePrompt>,
    /// The open "open this file to edit it?" question, raised when the user
    /// tries to type into a diff.
    edit_prompt: Option<EditPrompt>,
    /// Tasks (or lone worktrees) whose archive/delete is running off-thread.
    ending: HashMap<String, lifecycle::EndKind>,
    /// An archive/delete waiting on its loss check or the user's answer.
    end_confirm: Option<lifecycle::EndConfirm>,
    /// The merge-pull-request dialog, opened from a task row's menu.
    merge_dialog: Option<MergeDialog>,
    /// The Archived list (tasks and plain worktrees), opened from the sidebar.
    archived_tasks: Option<ui::archived_tasks::ArchivedTasksDialog>,
    /// The Archived projects list, opened from the sidebar.
    archived_projects: Option<ui::archived_projects::ArchivedProjectsDialog>,
    /// The archived task (its id) or plain worktree (its registry id) whose
    /// restore is running off-thread. Kept here, not on the list, so
    /// closing and reopening it can't start a second.
    restoring_task: Option<String>,
    /// Setup paused until the user approves these repos' committed hooks.
    hook_trust: Option<HookTrustPrompt>,
    /// Environment Starts for other tasks waiting for their approval, shown
    /// one by one once `hook_trust` is answered.
    hook_trust_waiting: Vec<HookTrustPrompt>,
    /// The consent dialog of a built-in environment's Start (M5): open
    /// until Send and start or Don't start.
    env_consent: Option<environments_builtin::EnvConsentPrompt>,
    /// Starts of other environments asked while it was open (task id,
    /// repo), each asked afresh once it is answered.
    env_consent_waiting: Vec<(String, String)>,
    /// Focused while the consent dialog is open, for its Escape.
    env_consent_focus: ui::ModalFocus,
    /// Task environments: records, what the poll saw, pending auto-starts.
    envs: environments::Envs,
    /// Settings > Environments: the machine's form, Save, Test connection.
    machine_form: environments_machine::MachineForm,
    /// The latest status message ("archived ‘x’", "push failed: …"), shown
    /// as a toast until [`NOTE_TTL`] after `note_at`. Set it with `set_note`.
    note: String,
    note_at: Option<std::time::Instant>,
    /// The toast reports a failure (`set_error_note`): drawn in red, and it
    /// hides a browser page while it shows ([`render::toast_hides_page`]).
    note_failed: bool,
    forge_status: HashMap<PathBuf, HashMap<String, BranchStatus>>,
    agent_status: HashMap<PathBuf, AgentState>,
    /// oo-remote: marks cache, phone server lifecycle, keep-awake.
    remote: remote::RemoteRuntime,
    _poller: Option<Poller>,
    /// Watches the PRs of task members for reviews, failed CI and conflicts.
    pr_watcher: Option<forge::PrWatcher>,
    /// What the watcher remembers, by task slug then member worktree id. A
    /// slug is present once its file on disk was read.
    pr_watch: HashMap<String, HashMap<String, pr_watch::MemberWatch>>,
    /// The PR news card open in the sidebar, under its chip: `(task id,
    /// member worktree id)`.
    pr_news_card: Option<(String, String)>,
    /// Members (`task id/worktree id`) whose news Send is handing to their
    /// agent: the button waits, so a second press cannot type it twice.
    pr_news_sending: std::collections::HashSet<String>,
    /// The URLs of the PRs a merge is running for, so a reopened dialog
    /// cannot start a second one.
    merging_prs: std::collections::HashSet<String>,
    /// One watcher for every StatusFile-signalled worktree (pi, Claude Code).
    status_source: Option<StatusFileSource>,
    /// Watches the selected root's files so the diff panel keeps up with an
    /// agent's edits in near real time (retargeted on every selection change).
    diff_watch: crate::diff_watch::DiffWatcher,
    /// Watches every repo's `.git` so the sidebar's ahead/behind/dirty badges
    /// follow git itself, not just the structural mutations `refresh()` runs on.
    git_watch: crate::git_watch::GitWatcher,
    /// A live status recompute is in flight. Two overlapping passes would spawn
    /// twice the git processes to agree on the same numbers, and the watcher can
    /// fire far faster than git can answer.
    status_pending: bool,
    /// A recompute was asked for while one was in flight. Dropping that request
    /// is how badges went stale: the pass in flight had already read git
    /// *before* the event that asked again, so its answer predates it, and
    /// nothing re-asked until the 10 s backstop — or never, if the backstop
    /// itself landed mid-flight. Set instead of dropped, and run once more when
    /// the current pass lands.
    status_rerun: bool,
    /// The tools panel fills the center's space (⤢ in its header, or a
    /// double-click on its splitter). Session-only on purpose: launching into
    /// a window with the terminals hidden would read as the app having lost
    /// them. The center is not rendered meanwhile, so terminals keep their
    /// size rather than being squeezed to zero columns.
    tools_maximized: bool,
    /// The selected root's standing against its own tracking branch, tagged with
    /// the path it was measured in. Tagged rather than bare because the answer
    /// arrives asynchronously and the user may have selected another worktree by
    /// then — a push count from the previous selection is worse than none.
    push_state: Option<(PathBuf, worktrees::PushState)>,
    /// The push control is armed: the next click pushes. Cleared by selecting
    /// anything else, so an armed button never survives the branch it was for.
    push_armed: bool,
    /// A push is running. The control shows it and stops accepting clicks —
    /// git would reject the second one anyway, but only after the user has been
    /// given two "pushing…" states to interpret.
    pushing: bool,
    /// A push-state probe is in flight (same reasoning as `status_pending`).
    push_probe_pending: bool,
    /// Parsed diff rows per file, for the life of the current diff. Rendering
    /// takes `&self`, hence the `RefCell`; the view is single-threaded.
    ///
    /// Bodies are fetched one file at a time now, so an entry also has to be
    /// able to say "asked for, not here yet" — without that state every frame
    /// of the wait would spawn another `git diff` for the same file.
    row_cache: std::cell::RefCell<HashMap<String, FileRows>>,
    /// Binary files' bodies (sizes and decoded images), like `row_cache` for
    /// text and emptied with it (`clear_body_caches`).
    binary_cache: std::cell::RefCell<HashMap<String, ui::BinaryBody>>,
    /// Syntax colours per file for the diff body, emptied with `row_cache`.
    syntax_cache: std::cell::RefCell<HashMap<String, ui::SyntaxState>>,
    /// Where the adapters materialize their extensions and shims.
    state_dir: PathBuf,
    prefs: Prefs,
    prefs_path: PathBuf,
    drag: Option<DragState>,
    bus: Bus,
    focus_handle: FocusHandle,
    /// Focus target for the hosted-editor content wrapper. That wrapper carries
    /// the `"Workspace"` key context and the workspace action handlers, so
    /// focusing it makes ⌘P / ⌘⇧F resolve even when no file is open — otherwise
    /// focus drifts to the `"Harness"` root, which has neither, and the
    /// keystrokes silently no-op.
    editor_host_focus: FocusHandle,
    /// Focus target for the diff surface. Needed because the surface listens for
    /// keystrokes — typing over a selected line is one of the two ways to say
    /// "I want to edit this" — and gpui delivers key events only along the
    /// focus path. Without it a Diff tab would take focus nowhere and swallow
    /// nothing, which reads as the trigger simply not working.
    diff_surface_focus: FocusHandle,
    /// Scroll state of the changed-files list, so ↑/↓ can keep the selected
    /// file in view.
    diff_files_scroll: gpui::ScrollHandle,
    /// Latest resource sample driving the sidebar band; `None` until the first
    /// tick lands (and while CPU has no delta yet).
    resource: Option<crate::resource_monitor::Snapshot>,
    /// Rolling trail of recent totals, drawn as the band's sparklines.
    resource_history: crate::resource_monitor::History,
    /// Latest listening-ports sample for the Ports tool tab; `None` until the
    /// tab is first shown. Sampled only while the tab is visible.
    ports_sample: Option<crate::ports::PortsSample>,
    /// Ports scans are numbered as they start; `ports_seq_applied` is the
    /// newest one shown, so an older scan finishing late is dropped.
    ports_seq_issued: u64,
    ports_seq_applied: u64,
    /// One Ports scan at a time (`ports::ScanGate`).
    ports_gate: crate::ports::ScanGate,
    /// When `ports_sample` was taken, and whether the last scan failed: an
    /// old sample is shown as updating, never as current.
    ports_sample_at: Option<std::time::Instant>,
    ports_scan_failed: bool,
    /// Which Ports sort dropdown is open, if any.
    ports_sort_menu: Option<crate::workspace::ui::ports_panel::SortMenu>,
    /// The last press on a sort dropdown's button (which menu, where), so the
    /// open menu's outside handler leaves that press to the button
    /// (`ports_panel::dismisses`).
    ports_sort_trigger_press: Option<(
        crate::workspace::ui::ports_panel::SortMenu,
        gpui::Point<Pixels>,
    )>,
    /// The Device tab: booted simulators, the one watched, and what should
    /// run. Per window; the task, worktree and center-tab switch paths never
    /// touch it.
    device_tab: crate::devices::tab_state::DeviceTab,
    /// The watched device's picture, its own entity so frames redraw it
    /// alone.
    device_screen: Entity<crate::workspace::ui::device_panel::DeviceScreen>,
    /// Whether `device_tab` was last told it is on screen
    /// (`sync_device_visibility`).
    device_shown: bool,
    /// Numbers each stream or screenshot-loop start; `device_live` is the
    /// running one's, `None` while nothing runs. Reports from any other
    /// generation are dropped.
    device_generation: u64,
    device_live: Option<u64>,
    /// A device list is being fetched; one at a time.
    device_listing: bool,
    /// The first device list has landed (before that the tab shows nothing
    /// rather than "No simulator running").
    device_listed: bool,
    /// The last device list's error, while it failed (shown until a list
    /// first lands).
    device_list_error: Option<String>,
    /// A Reduced-mode screenshot is being taken. One at a time across
    /// loops: a loop started while a stopped one's shot lands waits for it.
    device_shot_in_flight: bool,
    /// The simulator picker's menu, and the last press on its button (the
    /// open menu's outside handler leaves that press to the button).
    device_menu_open: bool,
    device_menu_press: Option<gpui::Point<Pixels>>,
    /// The picker's list: the simulators from the last good simctl list
    /// (none when Xcode is missing) and the latest Android groups, which
    /// count whatever simctl says.
    device_list: crate::devices::simctl::DeviceList,
    /// The last successful SDK inventory, including AVDs currently running.
    device_avd_inventory: Vec<crate::devices::DeviceInfo>,
    device_avd_list_error: Option<String>,
    /// A shut-down device picked in the menu: the tab offers to boot it in
    /// place of the picture, until it is running or another device is
    /// picked.
    device_boot_offer: Option<crate::devices::DeviceInfo>,
    /// Pending Android boots by device ID. A completed launch records the
    /// exact run until the picker sees it or the process exits.
    device_booting: HashMap<String, Option<crate::devices::AndroidRunning>>,
    /// The device the Shut down confirm asks about, captured from the
    /// picture on screen when Shut down was clicked.
    device_shutdown_confirm: Option<crate::devices::DeviceInfo>,
    /// A Device tab control (boot and shutdown included) is running; one at
    /// a time, and clicks wait. Which bar control it is (drawn pressed), and
    /// whether it has run long enough to dim the bar and say so
    /// (`device_control_ticket` numbers the runs for that check).
    device_control_in_flight: bool,
    device_control_running: Option<crate::devices::controls::Control>,
    device_control_slow: bool,
    device_control_ticket: u64,
    /// This Xcode's `devicectl` can rotate a simulator (asked off the UI
    /// thread when the tab appears); Rotate is offered only then.
    device_can_rotate: bool,
    /// That question is being asked; one ask at a time.
    device_rotate_asking: bool,
    /// The Android SDK has adb (found off the UI thread with each list):
    /// an emulator's Dark/Light and Text size run it, and are offered only
    /// then.
    device_adb: bool,
    /// The last known appearance of a device, read when it starts showing
    /// and after each switch: the appearance button names the other one.
    device_appearance: Option<(String, crate::devices::controls::Appearance)>,
    /// The thread that owns the live stream; started on the first stream.
    #[cfg(target_os = "macos")]
    device_worker: Option<crate::devices::worker::StreamWorker>,
    /// The running stream's frame slot.
    #[cfg(target_os = "macos")]
    device_frames: Option<crate::devices::worker::Frames>,
    /// The size an emulator's stream asks for, re-asked (debounced) as the
    /// picture's area changes.
    #[cfg(target_os = "macos")]
    device_side: crate::workspace::ui::device_panel::SideRequest,
    /// Where the stream thread and the stream report; the receiving end is a
    /// task spawned in `new`.
    #[cfg(target_os = "macos")]
    device_to_ui: futures::channel::mpsc::UnboundedSender<crate::devices::worker::StreamMsg>,
    /// Project roots the user archived — hidden from the active list but kept so
    /// they can be restored. Persisted to `archived.json`; never deletes files.
    archived_repos: Vec<PathBuf>,
    archived_path: PathBuf,
    /// A removal waiting on the confirm dialog — so a stray click can't drop
    /// a whole project.
    confirm_removal: Option<Removal>,
    /// The scripts editor's Ready-made menu is open.
    ready_menu: bool,
    /// Where the last press on the Ready-made chip was, so the open menu's
    /// outside handler leaves that press to the chip.
    ready_menu_press: Option<gpui::Point<Pixels>>,
    /// A ready-made pair waiting on its "Replace…?" confirm.
    ready_confirm: Option<actions::hooks_edit::ReadyConfirm>,
    /// A ready-made start and stop pair about to replace the user's own
    /// scripts, waiting on its confirm dialog.
    confirm_script_pair: Option<ScriptPairConfirm>,
    /// A ready-made pair's files are being checked or written, off the UI
    /// thread: another choice waits until they are.
    script_pair_busy: bool,
    /// Software factory runs and their blueprint (`factory.rs`).
    factory: factory::FactoryState,
    /// The Linear sign-in and New Task's ticket picker.
    linear: linear::LinearState,
    github: github_issues::GithubState,
}

/// Hooks that need approval before setup runs: a repo's committed ones or
/// machine-local override, or the task's own scripts. Or, from an
/// environment's Start, its project's scripts.
#[derive(Clone, Debug)]
pub(crate) struct HookTrustPrompt {
    pub repos: Vec<HookApproval>,
    /// What approving goes on to do.
    pub then: AfterTrust,
}

/// What [`HookTrustPrompt`]'s Trust goes on to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AfterTrust {
    /// Run the selection's setup; `autostart` as `run_visible_setup_hooks`
    /// was given it. `starts`: environments start with the task once it
    /// succeeds, which the prompt says.
    Setup { autostart: bool, starts: bool },
    /// Start (or redeploy) each of `repos`' environments on `task_id`,
    /// without running setup.
    Start {
        task_id: String,
        repos: Vec<String>,
        redeploy: bool,
        /// Started by the Start with the task switch.
        auto: bool,
    },
}

/// One set of hooks [`HookTrustPrompt`] asks about, as it was read.
#[derive(Clone, Debug)]
pub(crate) struct HookApproval {
    /// The project's display name, or `task <slug>`.
    pub name: String,
    /// The folder the scripts are shown relative to.
    pub root: PathBuf,
    pub review: worktrees::ScriptReview,
    pub allow_unshown: bool,
    /// What [`worktrees::HookTrust::approve`] records.
    pub key: String,
    pub print: String,
}

/// What the remove-confirmation dialog is asking about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Removal {
    /// An active project, by display name.
    Project(String),
    /// An entry in the archived list, by root.
    Archived(PathBuf),
    /// A project's setup and teardown scripts (hooks editor's **Clear**),
    /// by project name.
    HookScripts(String),
}

/// The hooks editor's **Use sbx scripts** over scripts the user edited.
#[derive(Debug, Clone)]
pub(crate) struct ScriptPairConfirm {
    pub(crate) repo: String,
    pub(crate) pair: &'static ScriptPair,
    /// A start or stop phase lists other scripts, which stop running.
    pub(crate) drops_listed: bool,
}

/// How many samples the sidebar sparkline retains (≈2 min at the 2 s cadence).
const RESOURCE_HISTORY: usize = 60;

// The chrome view's methods are split across the `workspace/` module by
// feature area; each file is an `impl HarnessWorkspace` block. Only the
// constructor, shared types, the Render/Focusable roots, and free
// helpers live here.
mod actions;
mod agents;
mod construct;
mod diff_rows;
mod file_list;
mod environments;
mod environments_builtin;
mod environments_machine;
pub(crate) mod glyphs;
mod navigation;
mod prefs;
mod render;
mod sidebar_sort;
mod task_groups;
pub(crate) use agents::*;
pub(crate) use diff_rows::*;
pub(crate) use prefs::*;
pub(crate) use render::*;
mod a2a;
mod factory;
mod factory_board;
mod factory_load;
mod factory_ci;
mod factory_queue;
mod factory_schedules;
mod factory_trust;
mod factory_screen;
mod factory_link;
mod factory_workflows;
mod factory_skills;
mod factory_deliver;
mod factory_restack;
mod factory_ci_watch;
mod factory_stalls;
mod factory_controls;
mod linear;
mod linear_auth;
mod github_issues;
mod workflow_chat;
mod workflow_edit;
mod workflow_store;
mod workflows_watch;
mod agent_restart;
mod coordinator;
mod pr_watch;
mod oo_hub;
pub(crate) mod plain_scope;
pub(crate) mod lifecycle;
pub(crate) mod remote;
mod state;
mod tab_look;
pub(crate) use tab_look::*;
mod ui;

/// One matching line in the Files → Search panel.
#[derive(Debug, Clone)]
pub(crate) struct ProjectSearchHit {
    /// 1-based line number (same convention as the diff gutter / `open_file_at`).
    pub line: u32,
    /// The full line text (trimmed of trailing newline).
    pub text: String,
}

/// Matches for one file, keyed by worktree-relative path.
#[derive(Debug, Clone)]
pub(crate) struct ProjectSearchFile {
    pub path: String,
    pub hits: Vec<ProjectSearchHit>,
}

/// Live state for the harness project-search panel (not Zed's DeploySearch tab).
struct ProjectSearchUi {
    query: Entity<Editor>,
    _query_sub: gpui::Subscription,
    /// Bumped on every new query so a slow prior search is discarded.
    generation: u64,
    results: Vec<ProjectSearchFile>,
    searching: bool,
    /// Soft status: "Searching…", "No matches", limit note, etc.
    status: String,
}

fn now_stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

/// A minimal text tooltip — a styled popover label shown on hover, so
/// icon-only controls (the tab `×`, the reviewed checkbox, the font-size
/// steppers) carry a readable name. Native apps have no ARIA; a hover label
/// is the accessible-name affordance available here.
struct TextTooltip {
    text: gpui::SharedString,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tip_label(self.text.clone(), cx)
    }
}

/// A [`tip`]'s look: `text` on a small rounded (`rounded_md`) panel.
pub(crate) fn tip_label(text: gpui::SharedString, cx: &App) -> gpui::Div {
    let hx = theme(cx);
    // Cap width so longer help (new-task info) wraps instead of spanning
    // the whole window; short tips stay compact because content shrinks.
    div()
        .bg(hx.surface2)
        .border_1()
        .border_color(hx.border2)
        .rounded_md()
        .px_1p5()
        .py_0p5()
        .max_w(px(280.0))
        .text_xs()
        .text_color(hx.tx0)
        .child(text)
}

/// Build the closure `.tooltip()` wants: it hands back a fresh tooltip view
/// each time the pointer settles on the element it is attached to.
pub(crate) fn tip(
    text: impl Into<gpui::SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| TextTooltip { text: text.clone() }).into()
}

/// Which edge of its trigger a [`dropdown`] lines up with.
#[derive(Clone, Copy)]
pub(crate) enum DropAlign {
    Left,
    Right,
}

/// A dropdown's list, drawn over everything else: below its trigger, or
/// above it when below would run off the window (a control near the
/// window's bottom). A child of the `relative()` box the trigger fills: it
/// covers that box to learn where the trigger is, without taking its clicks.
/// The list should have no margin; the gap to the trigger is added here.
pub(crate) fn dropdown(list: impl IntoElement, align: DropAlign) -> impl IntoElement {
    let list = list.into_any_element();
    gpui::canvas(
        move |trigger, window, cx| {
            let (corner, anchor) = match align {
                DropAlign::Left => (gpui::Anchor::BottomLeft, gpui::Anchor::TopLeft),
                DropAlign::Right => (gpui::Anchor::BottomRight, gpui::Anchor::TopRight),
            };
            // `attach` moves the list above the trigger (the gap with it)
            // when that side fits better; snapping then keeps it inside the
            // window sideways.
            let popup = gpui::anchored()
                .attach(trigger, corner)
                .anchor(anchor)
                .offset(gpui::point(px(0.0), px(4.0)))
                .snap_to_window()
                .child(list);
            // A deferred draw is only prepainted and painted, so it is laid
            // out here, at its own size, as zed's editor popovers are.
            let mut popup = popup.into_any_element();
            let content = gpui::size(gpui::AvailableSpace::MaxContent, gpui::AvailableSpace::MaxContent);
            popup.layout_as_root(content, window, cx);
            window.defer_draw(popup, window.element_offset(), 0, None);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod slugify_tests {
    use super::task_name_slug;

    #[test]
    fn slugify_makes_feat_branch_placeholders() {
        assert_eq!(task_name_slug("fix login bug"), "fix-login-bug");
        assert_eq!(task_name_slug(""), "task");
        assert_eq!(task_name_slug("  Hello, World!  "), "hello-world");
    }
}
