//! The Workflows page's chat column: talk to an agent about the chosen
//! custom workflow; it edits a working copy, and the app checks and saves
//! it (`workflow_chat`). The transcript lives in memory only, cleared when
//! another workflow is shown or the page closes.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ::factory::Permissions;

use super::super::*;
use super::factory_view::fv_button;
use super::new_task::task_input;
use super::workflows_view::{EntryKind, WorkflowsView, other_names};
use crate::review_overview::models::ModelCatalog;
use crate::workspace::factory::Origin;
use crate::workspace::workflow_chat::{
    Before, ChatMessage, Speaker, TurnOutcome, TurnReply, TurnRequest, chat_availability,
    build_prompt, finish_turn, run_turn, undo,
};
use crate::workspace::workflow_store::{SaveError, content_hash, read_folder};

/// What a built-in shows instead of the input.
pub(crate) const DUPLICATE_HINT: &str = "Duplicate this workflow to change it by chat.";
/// What a workflow with unsaved hand edits shows instead of the input.
pub(crate) const DIRTY: &str = "Save or discard your changes to chat.";
/// The standing warning above the input on an unattended workflow.
pub(crate) const UNATTENDED_WARNING: &str =
    "This workflow is unattended: stage prompts the chat writes will run without asking.";
/// The agent touched `permissions` or an approval step, which were kept.
pub(crate) const LOCK_NOTICE: &str =
    "The chat can't change Unattended or a stage's approval step; change them in the workflow's settings.";
/// The files changed on disk while the agent worked.
pub(crate) const CHANGED_DURING_TURN: &str =
    "The workflow changed while the agent worked; ask again.";
/// Undo found the files changed since the turn saved them.
pub(crate) const CHANGED_SINCE: &str = "The workflow changed since; nothing was undone.";
/// The notice of a saved turn; the newest one Undo can put back carries the
/// Undo link.
pub(crate) const SAVED: &str = "Saved.";
/// A turn that changed nothing and said nothing.
pub(crate) const NO_CHANGES: &str = "No changes.";

/// What the chat column shows for the chosen entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelState {
    /// No column: a file that did not load, or one another replaces.
    Hidden,
    /// The column, with this in place of the input.
    Disabled(&'static str),
    /// The input, under `warning` when there is one.
    Ready { warning: Option<&'static str> },
}

/// The column for an entry of `kind`, with unsaved hand edits (`dirty`),
/// whose workflow runs with `permissions`.
pub(crate) fn panel_state(kind: EntryKind, dirty: bool, permissions: Permissions) -> PanelState {
    match kind {
        EntryKind::Broken | EntryKind::Replaced => PanelState::Hidden,
        EntryKind::Builtin => PanelState::Disabled(DUPLICATE_HINT),
        EntryKind::Yours if dirty => PanelState::Disabled(DIRTY),
        EntryKind::Yours => PanelState::Ready {
            warning: (permissions == Permissions::Unattended).then_some(UNATTENDED_WARNING),
        },
    }
}

/// The app's notices for a turn's outcome, in order; `replied`: the agent's
/// reply was not empty.
pub(crate) fn outcome_notices(outcome: &TurnOutcome, replied: bool) -> Vec<String> {
    let lock = |locked: bool| locked.then(|| LOCK_NOTICE.to_string());
    match outcome {
        TurnOutcome::Saved { locked, .. } => {
            std::iter::once(SAVED.to_string()).chain(lock(*locked)).collect()
        }
        TurnOutcome::Unchanged { locked: false } if !replied => vec![NO_CHANGES.to_string()],
        TurnOutcome::Unchanged { locked } => lock(*locked).into_iter().collect(),
        TurnOutcome::NotSaved { problems } => vec![format!("Not saved: {}", problems.join("; "))],
        TurnOutcome::ChangedOnDisk => vec![CHANGED_DURING_TURN.to_string()],
        TurnOutcome::Dirty => vec![DIRTY.to_string()],
    }
}

/// A saved turn that Undo can put back.
#[derive(Debug)]
pub(crate) struct Undoable {
    /// The files the turn saved over.
    pub before: Before,
    /// The hash of the files it saved.
    pub saved_hash: u64,
    /// Its "Saved." notice in the transcript, which carries the Undo link.
    pub notice: usize,
}

/// The saved turns Undo steps back through, one per Undo, newest last. Each
/// began on the files the one below it saved; when the files changed
/// between turns, the turns below can no longer be put back, so they go.
#[derive(Debug, Default)]
pub(crate) struct UndoStack(Vec<Undoable>);

impl UndoStack {
    pub(crate) fn push(&mut self, turn: Undoable) {
        if self.0.last().is_some_and(|top| top.saved_hash != turn.before.hash) {
            self.0.clear();
        }
        self.0.push(turn);
    }

    /// The turn the next Undo puts back.
    pub(crate) fn newest(&self) -> Option<&Undoable> {
        self.0.last()
    }

    /// The newest turn was undone, leaving the files at `restored`; the
    /// turn below is next, if it saved those files.
    pub(crate) fn undone(&mut self, restored: u64) {
        self.0.pop();
        if self.0.last().is_some_and(|top| top.saved_hash != restored) {
            self.0.clear();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The message that carries the Undo link: the "Saved." notice of the turn
/// the next Undo puts back, while Undo can be used.
pub(crate) fn undo_link_at(stack: &UndoStack, can_undo: bool) -> Option<usize> {
    can_undo.then(|| stack.newest().map(|turn| turn.notice)).flatten()
}

/// The notice for an Undo that failed with `error` (other than the files
/// having changed since).
pub(crate) fn undo_failed(error: &SaveError) -> String {
    format!("Nothing was undone: {}.", error.to_string().trim_end_matches('.'))
}

/// Why there is no input when no agent is offered at all.
#[cfg(target_os = "macos")]
fn no_agent_reason() -> String {
    chat_availability(ReviewCli::ALL[0])
        .err()
        .unwrap_or_default()
        .to_string()
}

/// Why there is no input when no agent is offered at all.
#[cfg(not(target_os = "macos"))]
fn no_agent_reason() -> String {
    "The chat isn't available on this system yet.".to_string()
}

/// The column's width, open and collapsed.
const CHAT_W: f32 = 340.0;
const CHAT_COLLAPSED_W: f32 = 36.0;

/// The ids of the column's dropdowns, in `WorkflowsView::picker_open`.
const CLI_PICKER: &str = "chat-cli";
const MODEL_PICKER: &str = "chat-model";
const PROJECT_PICKER: &str = "chat-project";

/// The chat about the chosen workflow, in memory only.
#[derive(Default)]
pub(crate) struct ChatState {
    pub messages: Vec<ChatMessage>,
    /// The turn running; dropping it stops the agent.
    pub running: Option<ReviewRun>,
    /// The project the agent may read; `None`: "No project".
    pub project: Option<PathBuf>,
    /// Why the last turn's result was not saved, for the next prompt.
    pub last_problems: Vec<String>,
    /// The saved turns Undo can put back, newest last.
    pub undo: UndoStack,
    pub collapsed: bool,
    /// The message box; made once the page has a window to make it in.
    pub input: Option<Entity<Editor>>,
    /// The workflow this chat is about: showing another clears it.
    pub origin: Option<Origin>,
    pub scroll: gpui::ScrollHandle,
}

impl ChatState {
    /// Forget the conversation (and stop its turn); the project, the
    /// column's look and what is typed stay (another workflow resets the
    /// project and what is typed: `workflows_chat_follow`).
    fn clear_turns(&mut self) {
        self.messages.clear();
        self.running = None;
        self.last_problems.clear();
        self.undo.clear();
    }

    fn notice(&mut self, text: impl Into<String>) {
        self.messages.push(ChatMessage {
            from: Speaker::Notice,
            text: text.into(),
        });
        self.scroll.scroll_to_bottom();
    }
}

/// The width the chat column takes beside the graph (its border included).
pub(super) fn chat_width(view: &WorkflowsView) -> f32 {
    match view.chat_state() {
        PanelState::Hidden => 0.0,
        _ if view.chat.collapsed => CHAT_COLLAPSED_W + 1.0,
        _ => CHAT_W + 1.0,
    }
}

impl WorkflowsView {
    /// The column for the chosen entry; hidden when none is chosen.
    pub(super) fn chat_state(&self) -> PanelState {
        let Some(kind) = self.kind() else {
            return PanelState::Hidden;
        };
        let dirty = self.editing.as_ref().is_some_and(|e| e.dirty);
        let permissions = self.shown_bp().map(|bp| bp.permissions).unwrap_or_default();
        panel_state(kind, dirty, permissions)
    }

    /// The chosen entry's origin, when it is one of yours.
    fn chat_origin(&self) -> Option<Origin> {
        let i = self.chosen?;
        (self.kind()? == EntryKind::Yours).then(|| self.sources[i].origin.clone())
    }
}

/// One row of a chat dropdown: its label, whether it is the value now, why
/// it can't be picked, and what picking it does.
struct ChatChoice {
    label: String,
    current: bool,
    unavailable: Option<&'static str>,
    action: ChatAction,
}

#[derive(Clone)]
enum ChatAction {
    Cli(ReviewCli),
    Model(Option<String>),
    ReloadModels(ReviewCli),
    Project(Option<PathBuf>),
}

impl HarnessWorkspace {
    /// Keep the chat with the workflow shown: another workflow (or none)
    /// clears it, stops its turn and goes back to "No project". Makes the
    /// message box the first time.
    pub(super) fn workflows_chat_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        let origin = view.chat_origin();
        if view.chat.origin != origin {
            view.chat.clear_turns();
            view.chat.project = None;
            view.chat.origin = origin;
            if let Some(input) = view.chat.input.as_ref() {
                input.update(cx, |e, cx| e.clear(window, cx));
            }
        }
        if view.chat.input.is_none() {
            view.chat.input = Some(cx.new(|cx| {
                let mut e = Editor::auto_height(1, 8, window, cx);
                e.set_placeholder_text("Describe a change…", window, cx);
                e
            }));
        }
    }

    /// The chat's agent: the one chosen if offered, else as
    /// `ChatPreferences::chosen` falls back.
    fn workflow_chat_cli(&self) -> Option<ReviewCli> {
        self.prefs.workflow_chat.chosen(&self.prefs.review_overview)
    }

    /// Send what is typed as a turn: the agent edits a working copy of the
    /// workflow as it is on disk now, in the background.
    pub(crate) fn workflow_chat_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cli) = self.workflow_chat_cli() else {
            return;
        };
        let model = self.prefs.workflow_chat.model(cli).map(str::to_string);
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        if view.chat.running.is_some() || !matches!(view.chat_state(), PanelState::Ready { .. }) {
            return;
        }
        let (Some(i), Some(origin)) = (view.chosen, view.chat_origin()) else {
            return;
        };
        let Some(input) = view.chat.input.clone() else {
            return;
        };
        let request = input.read(cx).text(cx).trim().to_string();
        if request.is_empty() {
            return;
        }
        let (Origin::Folder(dir) | Origin::Legacy(dir)) = &origin else {
            return;
        };
        let before = match read_folder(dir) {
            Ok(folder) => Before {
                hash: content_hash(&folder),
                folder,
            },
            Err(e) => {
                view.chat.notice(format!("Could not read the workflow. {e}"));
                cx.notify();
                return;
            }
        };
        let chat = &mut view.chat;
        // The request goes in on its own; the transcript is what came before.
        let prompt = build_prompt(
            &chat.messages,
            &chat.last_problems,
            chat.project.as_deref(),
            &request,
        );
        chat.messages.push(ChatMessage {
            from: Speaker::You,
            text: request,
        });
        chat.scroll.scroll_to_bottom();
        let folder_name = match &origin {
            Origin::Folder(dir) => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => None,
        };
        let req = TurnRequest {
            origin,
            before,
            cli,
            model,
            project: chat.project.clone(),
            prompt,
            other_names: other_names(&view.sources, i),
            folder_name,
        };
        let run = ReviewRun::new();
        let worker = run.worker_flag();
        view.chat.running = Some(run);
        view.picker_open = None;
        input.update(cx, |e, cx| e.clear(window, cx));
        cx.notify();
        cx.spawn_in(window, async move |ws, cx| {
            let cancelled = Arc::clone(&worker);
            let (req, result) = cx
                .background_spawn(async move {
                    let result = run_turn(&req, cancelled);
                    (req, result)
                })
                .await;
            let _ = ws.update_in(cx, |ws, window, cx| {
                ws.workflow_chat_finish(&worker, req, result, window, cx)
            });
        })
        .detach();
    }

    /// A turn's run came back: unless it was stopped or the chat moved on,
    /// its reply shows and its working copy is checked and saved (with the
    /// editor's unsaved changes as they are now).
    fn workflow_chat_finish(
        &mut self,
        worker: &Arc<AtomicBool>,
        req: TurnRequest,
        result: Result<TurnReply, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        if !view.chat.running.as_ref().is_some_and(|run| run.owns(worker)) {
            return;
        }
        view.chat.running = None;
        let reply = match result {
            Ok(reply) => reply,
            // Nothing saved; the last problems still stand.
            Err(text) => {
                view.chat.notice(text);
                self.workflow_chat_refocus(window, cx);
                cx.notify();
                return;
            }
        };
        let replied = !reply.agent_text.is_empty();
        if replied {
            view.chat.messages.push(ChatMessage {
                from: Speaker::Agent,
                text: reply.agent_text,
            });
            view.chat.scroll.scroll_to_bottom();
        }
        let outcome = match reply.after {
            Err(text) => TurnOutcome::NotSaved { problems: vec![text] },
            Ok(after) => {
                let dirty_now = view.editing.as_ref().is_some_and(|e| e.dirty);
                let names: Vec<&str> = req.other_names.iter().map(String::as_str).collect();
                finish_turn(
                    &req.origin,
                    req.before,
                    after,
                    dirty_now,
                    &names,
                    req.folder_name.as_deref(),
                )
            }
        };
        // The turn's "Saved." notice comes first.
        let notice = view.chat.messages.len();
        for text in outcome_notices(&outcome, replied) {
            view.chat.notice(text);
        }
        view.chat.last_problems = match &outcome {
            TurnOutcome::NotSaved { problems } => problems.clone(),
            _ => Vec::new(),
        };
        if let TurnOutcome::Saved {
            before, saved_hash, ..
        } = outcome
        {
            view.chat.undo.push(Undoable {
                before,
                saved_hash,
                notice,
            });
            self.workflows_reload_written(window, cx);
        }
        self.workflow_chat_refocus(window, cx);
        cx.notify();
    }

    /// Put the cursor back in the message box, when it is shown and the
    /// keyboard is not in another field (a turn can take minutes).
    fn workflow_chat_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_ref() else {
            return;
        };
        if view.chat.collapsed || !matches!(view.chat_state(), PanelState::Ready { .. }) {
            return;
        }
        let Some(input) = view.chat.input.clone() else {
            return;
        };
        let handle = input.focus_handle(cx);
        let elsewhere = window
            .focused(cx)
            .is_some_and(|f| f != handle && f != view.focus);
        if !elsewhere {
            window.focus(&handle, cx);
        }
    }

    /// **Stop**: the turn's agent is stopped and nothing is saved.
    pub(crate) fn workflow_chat_stop(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        if view.chat.running.take().is_some() {
            view.chat.notice("Stopped.");
            cx.notify();
        }
    }

    /// **Undo**: the newest saved turn's files put back, unless they changed
    /// since; the turn before it is next. Not over unsaved hand edits. A
    /// turn that could not be undone stays, to try again.
    pub(crate) fn workflow_chat_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        if view.chat.running.is_some() {
            return;
        }
        if view.editing.as_ref().is_some_and(|e| e.dirty) {
            view.chat.notice(DIRTY);
            cx.notify();
            return;
        }
        let Some(origin) = view.chat_origin() else {
            return;
        };
        let Some(newest) = view.chat.undo.newest() else {
            return;
        };
        match undo(&origin, &newest.before, newest.saved_hash) {
            Ok(restored) => {
                view.chat.undo.undone(restored);
                view.chat.notice("Undone.");
                view.chat.last_problems.clear();
                self.workflows_reload_written(window, cx);
            }
            Err(SaveError::ChangedOnDisk) => view.chat.notice(CHANGED_SINCE),
            Err(e) => view.chat.notice(undo_failed(&e)),
        }
        cx.notify();
    }

    /// **Clear**: the conversation goes (a running turn stops).
    pub(crate) fn workflow_chat_clear(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.workflows_view.as_mut() {
            view.chat.clear_turns();
            view.picker_open = None;
            cx.notify();
        }
    }

    pub(crate) fn workflow_chat_set_project(
        &mut self,
        project: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.workflows_view.as_mut() {
            view.chat.project = project;
            view.picker_open = None;
            cx.notify();
        }
    }

    /// Chat with `cli` from now on (remembered), when it is offered.
    pub(crate) fn workflow_chat_set_cli(&mut self, cli: ReviewCli, cx: &mut Context<Self>) {
        if chat_availability(cli).is_err() {
            return;
        }
        self.prefs.workflow_chat.cli = Some(cli);
        save_prefs_to(&self.prefs_path, &self.prefs);
        if let Some(view) = self.workflows_view.as_mut() {
            view.picker_open = None;
        }
        cx.notify();
    }

    /// The chat agent's model (remembered per agent); `None`: its default.
    pub(crate) fn workflow_chat_set_model(
        &mut self,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(cli) = self.workflow_chat_cli() else {
            return;
        };
        let models = &mut self.prefs.workflow_chat.models;
        match model {
            Some(model) => models.insert(cli, model),
            None => models.remove(&cli),
        };
        save_prefs_to(&self.prefs_path, &self.prefs);
        if let Some(view) = self.workflows_view.as_mut() {
            view.picker_open = None;
        }
        cx.notify();
    }

    /// The Model dropdown opened: the agent's models from the last catalog
    /// stored, else asked of the CLI.
    fn workflow_chat_models_opened(&mut self, cx: &mut Context<Self>) {
        let Some(cli) = self.workflow_chat_cli() else {
            return;
        };
        if self.review_model_catalogs.contains_key(&cli) {
            return;
        }
        match crate::review_overview::models::read_cache(&self.state_dir, cli) {
            Some(models) => {
                self.review_model_catalogs.insert(cli, ModelCatalog::Ready(models));
            }
            None => self.load_review_model_catalog(cli, cx),
        }
    }

    fn workflow_chat_pick(&mut self, action: ChatAction, cx: &mut Context<Self>) {
        match action {
            ChatAction::Cli(cli) => self.workflow_chat_set_cli(cli, cx),
            ChatAction::Model(model) => self.workflow_chat_set_model(model, cx),
            // The list stays open, to fill in as the models come.
            ChatAction::ReloadModels(cli) => self.load_review_model_catalog(cli, cx),
            ChatAction::Project(project) => self.workflow_chat_set_project(project, cx),
        }
    }

    /// The chat column right of the graph: its header (agent, model,
    /// project, Clear), the transcript, and the message box or why there
    /// is none. Collapsed, a narrow strip that opens it.
    pub(super) fn render_workflow_chat(
        &self,
        view: &WorkflowsView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = view.chat_state();
        if state == PanelState::Hidden {
            return None;
        }
        let column = div()
            .id("workflows-chat")
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .min_h_0()
            .bg(hx.bg1)
            .border_l_1()
            .border_color(hx.border);
        let toggle = |collapsed: bool| {
            fv_button(
                "workflows-chat-toggle",
                if collapsed { "‹" } else { "›" },
                false,
                true,
                hx,
            )
            .aria_label(if collapsed { "Show the chat" } else { "Hide the chat" })
            .tooltip(tip(if collapsed { "Show the chat" } else { "Hide the chat" }))
            .on_click(cx.listener(|ws, _, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.chat.collapsed = !view.chat.collapsed;
                    view.picker_open = None;
                    cx.notify();
                }
            }))
        };
        if view.chat.collapsed {
            return Some(
                column
                    .w(px(CHAT_COLLAPSED_W))
                    .items_center()
                    .py(px(12.0))
                    .child(toggle(true))
                    .into_any_element(),
            );
        }
        let running = view.chat.running.is_some();
        let ready = matches!(state, PanelState::Ready { .. });
        let cli = self.workflow_chat_cli();
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_3()
            .py(px(12.0))
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .child("Chat"),
                    )
                    .child(
                        fv_button(
                            "workflows-chat-clear",
                            "Clear",
                            false,
                            !view.chat.messages.is_empty(),
                            hx,
                        )
                        .tooltip(tip("Forget this conversation"))
                        .on_click(cx.listener(|ws, _, _, cx| ws.workflow_chat_clear(cx))),
                    )
                    .child(toggle(false)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.chat_cli_picker(view, cli, hx, cx)))
                    .child(div().flex_1().min_w_0().child(self.chat_model_picker(view, cli, hx, cx))),
            )
            .child(self.chat_project_picker(view, hx, cx));
        let can_undo = ready && !running && !view.chat.undo.is_empty();
        let undo_at = undo_link_at(&view.chat.undo, can_undo);
        let messages = view
            .chat
            .messages
            .iter()
            .enumerate()
            .map(|(i, m)| chat_message(i, m, undo_at == Some(i), hx, cx));
        let transcript = div()
            .id("workflows-chat-transcript")
            .track_scroll(&view.chat.scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            .px_3()
            .py_3()
            .children(messages);
        let mut footer = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_3()
            .py_3()
            .border_t_1()
            .border_color(hx.border);
        if let PanelState::Ready { warning: Some(w) } = state {
            footer = footer.child(div().text_xs().text_color(hx.amber).child(w));
        }
        let quiet = |text: String| div().text_sm().text_color(hx.tx2).child(text);
        // A running turn keeps Stop, even if a hand edit disables the input.
        footer = match (state, cli) {
            _ if running => footer.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().text_color(hx.tx1).child("Working…"))
                    .child(
                        fv_button("workflows-chat-stop", "Stop", false, true, hx)
                            .tooltip(tip("Stop the agent; nothing is saved"))
                            .on_click(cx.listener(|ws, _, _, cx| ws.workflow_chat_stop(cx))),
                    ),
            ),
            (PanelState::Disabled(why), _) => footer.child(quiet(why.to_string())),
            (_, None) => footer.child(quiet(no_agent_reason())),
            _ => match view.chat.input.as_ref() {
                Some(editor) => footer.child(self.chat_input(editor, hx, cx)),
                None => footer,
            },
        };
        Some(
            column
                .w(px(CHAT_W))
                .child(header)
                .child(transcript)
                .child(footer)
                .into_any_element(),
        )
    }

    /// The message box: Enter sends, Shift+Enter starts a new line.
    fn chat_input(
        &self,
        editor: &Entity<Editor>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typed = editor.clone();
        let filled = !editor.read(cx).text(cx).trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                // Room for the editor's eight lines (`task_input` caps at 160).
                task_input("Chat message", editor, true, None, hx, cx)
                    .min_h(px(0.0))
                    .max_h(px(240.0))
                    .py(px(6.0))
                    .px(px(8.0))
                    // Enter in this box is the root's `menu::Confirm`.
                    .on_action(cx.listener(|ws, _: &::menu::Confirm, window, cx| {
                        ws.workflow_chat_send(window, cx)
                    }))
                    .on_key_down(cx.listener(move |_, ev: &gpui::KeyDownEvent, window, cx| {
                        let m = ev.keystroke.modifiers;
                        if ev.keystroke.key == "enter"
                            && m.shift
                            && !(m.control || m.alt || m.platform || m.function)
                        {
                            cx.stop_propagation();
                            typed.update(cx, |e, cx| e.newline(&editor::actions::Newline, window, cx));
                        }
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child("Enter sends · Shift+Enter for a new line"),
                    )
                    .child(
                        fv_button("workflows-chat-send", "Send", true, filled, hx)
                            .on_click(cx.listener(|ws, _, window, cx| ws.workflow_chat_send(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn chat_cli_picker(
        &self,
        view: &WorkflowsView,
        cli: Option<ReviewCli>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choices = ReviewCli::ALL
            .into_iter()
            .map(|option| ChatChoice {
                label: option.label().to_string(),
                current: Some(option) == cli,
                unavailable: chat_availability(option).err(),
                action: ChatAction::Cli(option),
            })
            .collect();
        let value = cli.map_or("No agent", ReviewCli::label).to_string();
        self.chat_picker(view, CLI_PICKER, "Chat agent", value, choices, hx, cx)
    }

    fn chat_model_picker(
        &self,
        view: &WorkflowsView,
        cli: Option<ReviewCli>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(cli) = cli else {
            let value = "Default model".to_string();
            return self.chat_picker(view, MODEL_PICKER, "Chat model", value, Vec::new(), hx, cx);
        };
        let catalog = self.review_model_catalogs.get(&cli);
        let models = match catalog {
            Some(ModelCatalog::Ready(models)) => models.as_slice(),
            _ => &[],
        };
        let chosen = self.prefs.workflow_chat.model(cli);
        let mut choices = vec![ChatChoice {
            label: "Default model".into(),
            current: chosen.is_none(),
            unavailable: None,
            action: ChatAction::Model(None),
        }];
        // A model remembered that the catalog does not list (or not yet).
        if let Some(id) = chosen.filter(|id| !models.iter().any(|m| m.id == *id)) {
            choices.push(ChatChoice {
                label: id.to_string(),
                current: true,
                unavailable: None,
                action: ChatAction::Model(Some(id.to_string())),
            });
        }
        choices.extend(models.iter().map(|m| ChatChoice {
            label: m.label.clone(),
            current: chosen == Some(m.id.as_str()),
            unavailable: None,
            action: ChatAction::Model(Some(m.id.clone())),
        }));
        choices.push(ChatChoice {
            label: match catalog {
                Some(ModelCatalog::Loading) => "Loading models…".into(),
                _ => "Reload models".into(),
            },
            current: false,
            unavailable: None,
            action: ChatAction::ReloadModels(cli),
        });
        let value = match chosen {
            Some(id) => models
                .iter()
                .find(|m| m.id == id)
                .map_or(id.to_string(), |m| m.label.clone()),
            None => "Default model".into(),
        };
        self.chat_picker(view, MODEL_PICKER, "Chat model", value, choices, hx, cx)
    }

    fn chat_project_picker(
        &self,
        view: &WorkflowsView,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = view.chat.project.as_ref();
        let mut choices = vec![ChatChoice {
            label: "No project".into(),
            current: chosen.is_none(),
            unavailable: None,
            action: ChatAction::Project(None),
        }];
        choices.extend(self.data.repos.iter().map(|repo| ChatChoice {
            label: repo.name.clone(),
            current: chosen == Some(&repo.repo_root),
            unavailable: None,
            action: ChatAction::Project(Some(repo.repo_root.clone())),
        }));
        let value = match chosen {
            None => "No project".to_string(),
            Some(path) => self
                .data
                .repos
                .iter()
                .find(|repo| repo.repo_root == *path)
                .map(|repo| repo.name.clone())
                .unwrap_or_else(|| path.display().to_string()),
        };
        let picker = self.chat_picker(view, PROJECT_PICKER, "Chat project", value, choices, hx, cx);
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_none().text_xs().text_color(hx.tx2).child("Project"))
            .child(div().flex_1().min_w_0().child(picker))
            .into_any_element()
    }

    /// A chat dropdown: its value, and while open its choices under it;
    /// one that can't be picked is dimmed, with why as its tip. Drawn the
    /// way the details panel's dropdowns are.
    #[allow(clippy::too_many_arguments)]
    fn chat_picker(
        &self,
        view: &WorkflowsView,
        id: &'static str,
        aria: &'static str,
        value: String,
        choices: Vec<ChatChoice>,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = view.picker_open.as_deref() == Some(id);
        let button = div()
            .id(gpui::SharedString::from(format!("workflows-{id}")))
            .role(gpui::Role::ComboBox)
            .aria_label(format!("{aria}: {value}"))
            .aria_expanded(open)
            .flex()
            .items_center()
            .gap_1()
            .w_full()
            .h(px(26.0))
            .px_2()
            .rounded_md()
            .bg(hx.bg0)
            .border_1()
            .border_color(if open { hx.accent } else { hx.border2 })
            .text_xs()
            .text_color(hx.tx0)
            .cursor_pointer()
            .capture_any_mouse_down(cx.listener(|ws, ev: &MouseDownEvent, _, _| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    view.picker_press = Some(ev.position);
                }
            }))
            .on_click(cx.listener(move |ws, _, _, cx| {
                if let Some(view) = ws.workflows_view.as_mut() {
                    let opening = view.picker_open.as_deref() != Some(id);
                    view.picker_open = opening.then(|| id.to_string());
                    if opening && id == MODEL_PICKER {
                        ws.workflow_chat_models_opened(cx);
                    }
                    cx.notify();
                }
            }))
            .child(div().flex_1().min_w_0().truncate().child(value))
            .child(div().flex_none().text_color(hx.tx2).child("▾"));
        let col = div().relative().w_full().child(button);
        if !open || choices.is_empty() {
            return col.into_any_element();
        }
        let items = choices.into_iter().enumerate().map(|(i, choice)| {
            let ChatChoice {
                label,
                current,
                unavailable,
                action,
            } = choice;
            let row = div()
                .id(gpui::SharedString::from(format!("workflows-{id}-{i}")))
                .role(gpui::Role::MenuItem)
                .aria_label(label.clone())
                .aria_selected(current)
                .flex()
                .items_center()
                .h(px(28.0))
                .px_2()
                .rounded_md()
                .text_sm()
                .child(label);
            match unavailable {
                Some(why) => row
                    .aria_description(why.to_string())
                    .text_color(hx.tx2)
                    .tooltip(tip(why)),
                None => row
                    .text_color(if current { hx.accent } else { hx.tx0 })
                    .cursor_pointer()
                    .hover(|d| d.bg(tint(hx.tx0, 0.08)))
                    .on_click(cx.listener(move |ws, _, _, cx| ws.workflow_chat_pick(action.clone(), cx))),
            }
        });
        let list = div()
            .id(gpui::SharedString::from(format!("workflows-{id}-list")))
            .mt_1()
            .min_w(px(200.0))
            .max_h(px(320.0))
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
        col.child(div().absolute().top_full().left_0().child(gpui::deferred(
            gpui::anchored().anchor(gpui::Anchor::TopLeft).snap_to_window().child(list),
        )))
        .into_any_element()
    }
}

/// One line of the transcript: who said it over what was said; the app's
/// notices quieter, the newest saved one with its Undo link.
fn chat_message(
    i: usize,
    m: &ChatMessage,
    undo_link: bool,
    hx: &HarnessTheme,
    cx: &mut Context<HarnessWorkspace>,
) -> AnyElement {
    let who = match m.from {
        Speaker::You => "You",
        Speaker::Agent => "Agent",
        Speaker::Notice => {
            return div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_2()
                .text_xs()
                .text_color(hx.tx1)
                .child(format!("· {}", m.text))
                .when(undo_link, |d| {
                    d.child(
                        div()
                            .id(gpui::SharedString::from(format!("workflows-chat-undo-{i}")))
                            .role(gpui::Role::Button)
                            .aria_label("Undo the chat's last change")
                            .text_color(hx.accent)
                            .cursor_pointer()
                            .hover(|d| d.underline())
                            .tooltip(tip("Put the workflow back as it was before this change"))
                            .on_click(cx.listener(|ws, _, window, cx| ws.workflow_chat_undo(window, cx)))
                            .child("Undo"),
                    )
                })
                .into_any_element();
        }
    };
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx2)
                .child(who),
        )
        .child(div().text_sm().text_color(hx.tx0).child(m.text.clone()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::workflow_chat::Before;
    use ::factory::WorkflowFolder;

    fn before() -> Before {
        Before {
            folder: WorkflowFolder {
                yaml: String::new(),
                prompts: Default::default(),
            },
            hash: 1,
        }
    }

    #[test]
    fn panel_state_for_builtin() {
        assert_eq!(
            panel_state(EntryKind::Builtin, false, Permissions::Guarded),
            PanelState::Disabled("Duplicate this workflow to change it by chat.")
        );
    }

    #[test]
    fn panel_state_when_dirty() {
        assert_eq!(
            panel_state(EntryKind::Yours, true, Permissions::Unattended),
            PanelState::Disabled("Save or discard your changes to chat.")
        );
    }

    #[test]
    fn panel_state_unattended_shows_warning() {
        assert_eq!(
            panel_state(EntryKind::Yours, false, Permissions::Unattended),
            PanelState::Ready {
                warning: Some(
                    "This workflow is unattended: stage prompts the chat writes will run without asking."
                )
            }
        );
        assert_eq!(
            panel_state(EntryKind::Yours, false, Permissions::Guarded),
            PanelState::Ready { warning: None }
        );
    }

    #[test]
    fn panel_state_hides_for_broken_and_replaced() {
        for kind in [EntryKind::Broken, EntryKind::Replaced] {
            assert_eq!(panel_state(kind, false, Permissions::Guarded), PanelState::Hidden);
        }
    }

    #[test]
    fn outcome_notices() {
        let lock = "The chat can't change Unattended or a stage's approval step; change them in the workflow's settings.";
        let saved = |locked| TurnOutcome::Saved {
            before: before(),
            saved_hash: 2,
            locked,
        };
        for replied in [true, false] {
            assert_eq!(super::outcome_notices(&saved(false), replied), vec!["Saved."]);
            assert_eq!(super::outcome_notices(&saved(true), replied), vec!["Saved.", lock]);
            assert_eq!(
                super::outcome_notices(&TurnOutcome::Unchanged { locked: true }, replied),
                vec![lock]
            );
            assert_eq!(
                super::outcome_notices(&TurnOutcome::ChangedOnDisk, replied),
                vec!["The workflow changed while the agent worked; ask again."]
            );
            assert_eq!(
                super::outcome_notices(&TurnOutcome::Dirty, replied),
                vec!["Save or discard your changes to chat."]
            );
            assert_eq!(
                super::outcome_notices(
                    &TurnOutcome::NotSaved {
                        problems: vec!["stage ‘x’ routes nowhere".into(), "no start".into()]
                    },
                    replied
                ),
                vec!["Not saved: stage ‘x’ routes nowhere; no start"]
            );
        }
        // Nothing changed: said only when the agent said nothing either.
        let unchanged = TurnOutcome::Unchanged { locked: false };
        assert!(super::outcome_notices(&unchanged, true).is_empty());
        assert_eq!(super::outcome_notices(&unchanged, false), vec!["No changes."]);
    }

    fn turn(before_hash: u64, saved_hash: u64, notice: usize) -> Undoable {
        let mut b = before();
        b.hash = before_hash;
        Undoable {
            before: b,
            saved_hash,
            notice,
        }
    }

    #[test]
    fn undo_steps_back_through_the_saved_turns() {
        // Two saved turns: 1 -> 2, then 2 -> 3; their notices at 1 and 4.
        let mut stack = UndoStack::default();
        assert_eq!(undo_link_at(&stack, true), None);
        stack.push(turn(1, 2, 1));
        stack.push(turn(2, 3, 4));
        assert_eq!(undo_link_at(&stack, true), Some(4));
        assert_eq!(undo_link_at(&stack, false), None);
        assert_eq!(stack.newest().map(|t| t.saved_hash), Some(3));
        stack.undone(2);
        assert_eq!(undo_link_at(&stack, true), Some(1));
        assert_eq!(stack.newest().map(|t| t.before.hash), Some(1));
        stack.undone(1);
        assert!(stack.is_empty());
        assert_eq!(undo_link_at(&stack, true), None);
    }

    #[test]
    fn undo_drops_turns_the_files_moved_on_from() {
        // A hand save between turns: the second began on 7, not on 2.
        let mut stack = UndoStack::default();
        stack.push(turn(1, 2, 1));
        stack.push(turn(7, 8, 4));
        assert_eq!(undo_link_at(&stack, true), Some(4));
        stack.undone(7);
        assert!(stack.is_empty());
        // An undo that left other files than the turn below saved.
        let mut stack = UndoStack::default();
        stack.push(turn(1, 2, 1));
        stack.push(turn(2, 3, 4));
        stack.undone(9);
        assert!(stack.is_empty());
    }

    #[test]
    fn undo_failure_has_one_full_stop() {
        assert_eq!(
            undo_failed(&SaveError::Link),
            "Nothing was undone: This workflow's folder is a link; edit it by hand."
        );
        assert_eq!(
            undo_failed(&SaveError::Invalid("x".into())),
            "Nothing was undone: the workflow cannot be saved (x)."
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn no_agent_says_the_chat_is_unavailable() {
        assert_eq!(no_agent_reason(), "The chat isn't available on this system yet.");
    }
}
