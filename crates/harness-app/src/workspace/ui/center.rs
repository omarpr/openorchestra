//! Split out of `workspace.rs` (see its module docs). Pure relocation:
//! `impl HarnessWorkspace` methods for this feature area.

use crate::conductor::Look;
use super::super::*;
use crate::workspace::remote::{mark_note, remote_menu_item};

/// The factory run bar's height, above the tab strip.
const FACTORY_BAR_H: f32 = 28.0;

/// The run bar's buttons that show the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarShow {
    /// **Open in Factory**.
    Open,
    /// **Answer**: the agent asked a question.
    Answer,
    /// **Review**: the stage awaits approval with open questions.
    Review,
}

/// What a click on run bar button `button` does for run `run_id` of task
/// `task_id`: activate the task's Factory tab on the run
/// ([`HarnessWorkspace::activate_factory_tab`]), with the answer box focused
/// for **Answer**, and the waiting stage's record open for **Review**
/// ([`HarnessWorkspace::review_factory_tab`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FactoryTabOpen {
    task_id: String,
    run_id: String,
    focus_answer: bool,
    review: bool,
}

fn bar_click(button: BarShow, task_id: &str, run_id: &str) -> FactoryTabOpen {
    FactoryTabOpen {
        task_id: task_id.to_string(),
        run_id: run_id.to_string(),
        focus_answer: button == BarShow::Answer,
        review: button == BarShow::Review,
    }
}

/// The label that follows the cursor while a tab (or project) is being dragged.
pub(crate) struct DragGhost {
    pub(crate) label: String,
    pub(crate) hx: HarnessTheme,
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_0p5()
            .rounded_md()
            .bg(self.hx.surface2)
            .border_1()
            .border_color(self.hx.accent)
            .text_xs()
            .font_family(self.hx.font_mono)
            .text_color(self.hx.tx0)
            .child(self.label.clone())
    }
}

impl HarnessWorkspace {
    pub(crate) fn render_center(
        &self,
        hx: &HarnessTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if crate::probe_paint() {
            log::info!(
                "paint: center selection={:?} pane={:?}",
                self.selection,
                self.resolve().map(|r| {
                    let p = self.panes.get(&r.key);
                    (
                        r.key.clone(),
                        p.map(|p| p.tabs.len()),
                        p.and_then(|p| p.active_tab()).map(|t| t.title.clone()),
                    )
                }),
            );
        }
        let Some(r) = self.resolve() else {
            return self.render_empty_center(hx, cx).into_any_element();
        };
        let pane = self.panes.get(&r.key);

        let content: AnyElement = match pane.and_then(|p| p.active_tab()) {
            Some(tab) => match &tab.content {
                TabContent::Terminal(t) => t.clone().into_any_element(),
                // The full editor. Its own actions are attached here (zed v1.2x
                // moved that out of `Workspace::render`), and it carries both
                // zed's `Workspace` key context and our `IdeWorkspace` one, so
                // the IDE-only dock shortcuts apply here and nowhere else.
                TabContent::Editor(ws) => div()
                    .key_context("IdeWorkspace")
                    .flex()
                    .size_full()
                    .child(
                        ws.update(cx, |workspace, cx| workspace.actions(div(), window, cx))
                            .key_context("Workspace")
                            .flex()
                            .size_full()
                            .child(ws.clone()),
                    )
                    .into_any_element(),
                TabContent::File { .. } => {
                    let Some(ws) = self.editor_workspace() else {
                        return div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child("Open a file from Files or Git")
                            .into_any_element();
                    };
                    if crate::probe_paint() {
                        log::info!("paint: center renders File tab");
                    }
                    let editor = ws
                        .update(cx, |workspace, cx| workspace.actions(div(), window, cx))
                        .key_context("Workspace")
                        .track_focus(&self.editor_host_focus)
                        .flex()
                        .size_full()
                        .child(ws.clone());
                    if self.hooks_edit.as_ref().is_some_and(|h| !h.legacy) {
                        div()
                            .flex()
                            .flex_col()
                            .size_full()
                            .child(self.render_hooks_bar(hx, cx))
                            .child(div().flex_1().min_h_0().child(editor))
                            .into_any_element()
                    } else {
                        editor.into_any_element()
                    }
                }
                TabContent::Chat(c) => c.clone().into_any_element(),
                TabContent::Browser(page) => page.clone().into_any_element(),
                TabContent::Diff => self.render_diff_surface(hx, None, true, cx),
                TabContent::ReviewOverview(overview) => {
                    self.render_review_overview(overview, hx, cx)
                }
                // The task's run, in its run pane (`task_run_panes`).
                TabContent::Factory => match r.task_id.as_deref() {
                    Some(task_id) => self.render_task_factory_tab(task_id, hx, window, cx),
                    None => div().into_any_element(),
                },
            },
            None => div().into_any_element(),
        };

        // The tabs scroll; the `+` does not. The scrolling row used to have no
        // width limit, so it grew to fit every tab and spilled under the tools
        // panel — the last tabs, and `+`, became unreachable. It now shrinks
        // (`min_w_0`) but never grows: `+` sits directly after the last tab,
        // and once the tabs overflow they scroll while `+` stays in view.
        // The pinned Factory tab sits before the scrolling row, so it stays
        // in view however far the other tabs scroll.
        // Finished stage tabs are not drawn: they fold into the `✓ N
        // finished` chip right after the pinned tabs. They stay open; the
        // active one is never folded, so it shows at its own place.
        let mut pinned = Vec::new();
        let mut chip = None;
        let mut tabs = div()
            .id("tab-strip")
            .flex()
            .flex_shrink(1.0)
            .min_w_0()
            .items_center()
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll);
        if let Some(p) = pane {
            // Pinned tabs lead the strip (`PaneSet::dropped_order` keeps
            // them first), so they split off the front.
            let lead = p.tabs.iter().take_while(|t| t.pinned()).count();
            let (fixed, scrolled) = p.tabs.split_at(lead);
            for tab in fixed {
                pinned.push(div().flex_none().child(self.render_tab(
                    hx,
                    tab,
                    tab.id == p.active,
                    cx,
                )));
            }
            let folded = self.pane_folded_tabs(&r.key, p);
            if !folded.is_empty() {
                chip = Some(self.render_folded_tabs_chip(hx, folded.len(), cx));
            }
            let drawn: Vec<&Tab> = scrolled
                .iter()
                .filter(|t| !folded.iter().any(|(id, _)| *id == t.id))
                .collect();
            for tab in &drawn {
                tabs = tabs.child(div().flex_none().child(self.render_tab(
                    hx,
                    tab,
                    tab.id == p.active,
                    cx,
                )));
            }
            // Bring a newly active tab into view (only on change). A pinned
            // tab is always in view; the others are indexed among the
            // scrolling row's children, the drawn tabs.
            if p.active != self.tab_scrolled_to.get() {
                if let Some(ix) = drawn.iter().position(|t| t.id == p.active) {
                    self.tab_scroll.scroll_to_item(ix);
                }
                self.tab_scrolled_to.set(p.active);
            }
        }
        let strip = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .h(px(34.0))
            .px_2()
            .gap_1()
            .bg(hx.bg1)
            .border_b_1()
            .border_color(hx.border)
            .children(pinned)
            .children(chip)
            .child(tabs)
            .child(div().flex_none().child(self.render_new_tab_button(hx, cx)));

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .bg(hx.bg0)
            .children(r.task_id.as_deref().and_then(|t| self.render_factory_bar(t, hx, cx)))
            .children(self.render_hooks_legacy_bar(hx, cx))
            .child(strip)
            .child(div().flex_1().h_full().min_h_0().child(content))
            .into_any_element()
    }

    /// Whether the run bar ([`FACTORY_BAR_H`] tall) is above the tab strip.
    fn factory_bar_shown(&self) -> bool {
        self.resolve()
            .and_then(|r| r.task_id)
            .and_then(|t| self.factory_run_for_task(&t))
            .and_then(|run| {
                let bp = self.factory_run_blueprint(&run.id);
                crate::workspace::factory::factory_bar_text(bp, run, true)
            })
            .is_some()
    }

    /// Where the tab strip's menus drop down from: below the top bar, the
    /// factory run bar and the move-scripts bar when they show, and the strip.
    fn tab_menu_top(&self) -> Pixels {
        px(72.0
            + if self.factory_bar_shown() { FACTORY_BAR_H } else { 0.0 }
            + if self.hooks_legacy_bar_shown() { super::hooks_move::LEGACY_BAR_H } else { 0.0 })
    }

    /// One line above the tab strip while the task's newest factory run is
    /// not completed: where it is, the button that moves it on, and
    /// **Open in Factory**, rightmost, which shows the run in the task's
    /// Factory tab (as **Answer** and **Review** do, with the answer box
    /// focused or the waiting stage's record open).
    fn render_factory_bar(
        &self,
        task_id: &str,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use crate::workspace::factory::{FactoryBarAction, factory_bar_text};
        let run = self.factory_run_for_task(task_id)?;
        let bp = self.factory_run_blueprint(&run.id);
        let (text, action) = factory_bar_text(bp, run, self.factory_run_held(&run.id))?;
        let color = match &run.state {
            ::factory::RunState::Failed { .. } => hx.red,
            ::factory::RunState::AwaitingApproval { .. } | ::factory::RunState::NeedsYou { .. } => {
                hx.amber
            }
            _ => hx.tx1,
        };
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .border_1()
                .border_color(if primary { hx.accent } else { hx.border })
                .when(primary, |d| d.bg(tint(hx.accent, 0.16)))
                .text_color(if primary { hx.accent } else { hx.tx1 })
                .cursor_pointer()
                .hover(|h| h.bg(hx.surface_hover))
                .child(label)
        };
        // Open in Factory, Answer and Review show the run in the task's own
        // Factory tab, not on the Factory page.
        let show = |button: BarShow| {
            let open = bar_click(button, task_id, &run.id);
            move |ws: &mut Self, _: &gpui::ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                if open.review {
                    ws.review_factory_tab(&open.task_id, &open.run_id, window, cx)
                } else {
                    ws.activate_factory_tab(&open.task_id, Some(&open.run_id), open.focus_answer, window, cx)
                }
            }
        };
        let open = button("factory-open", "Open in Factory", false).on_click(cx.listener(show(BarShow::Open)));
        let run_id = run.id.clone();
        let button = match action {
            FactoryBarAction::None => None,
            FactoryBarAction::Approve => Some(button("factory-approve", "Approve", true).on_click(
                cx.listener(move |ws, _, window, cx| {
                    ws.factory_approve(&run_id, window, cx);
                }),
            )),
            FactoryBarAction::Review => Some(
                button("factory-review", "Review", true).on_click(cx.listener(show(BarShow::Review))),
            ),
            FactoryBarAction::Retry => Some(button("factory-retry", "Retry", false).on_click(
                cx.listener(move |ws, _, window, cx| ws.factory_retry(&run_id, window, cx)),
            )),
            FactoryBarAction::Answer => Some(
                button("factory-answer", "Answer", true).on_click(cx.listener(show(BarShow::Answer))),
            ),
        };
        Some(
            div()
                .id("factory-bar")
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .h(px(FACTORY_BAR_H))
                .px_3()
                .bg(hx.bg1)
                .border_b_1()
                .border_color(hx.border)
                .child(
                    div()
                        .id("factory-bar-text")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(color)
                        .tooltip(tip(text.clone()))
                        .child(text),
                )
                // Open in Factory keeps its place, rightmost, whatever the
                // action: a click meant to open the run never lands on
                // Approve.
                .children(button)
                .child(open)
                .into_any_element(),
        )
    }

    /// The scripts bar's **Ready-made** chip (Start and Stop phases): a menu
    /// of start and stop script pairs to start from.
    fn render_ready_made(
        &self,
        hx: &HarnessTheme,
        repo: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.ready_menu;
        let chip = div()
            .id("hooks-ready-made")
            .px_1p5()
            .py_0p5()
            .rounded_md()
            .text_xs()
            .text_color(if open { hx.tx0 } else { hx.tx1 })
            .bg(if open { hx.surface } else { hx.bg1 })
            .border_1()
            .border_color(hx.border)
            .cursor_pointer()
            .hover(|d| d.bg(hx.surface_hover))
            .tooltip(tip("Start and stop scripts to start from"))
            .child("Ready-made")
            // Capture phase: before the open menu's outside handler sees
            // this same press, so that handler leaves it to the chip.
            .capture_any_mouse_down(cx.listener(|ws, ev: &MouseDownEvent, _, _| {
                ws.ready_menu_press = Some(ev.position);
            }))
            .on_click(cx.listener(move |ws, _, _, cx| {
                ws.ready_menu = !open;
                cx.notify();
            }));
        let mut col = div().relative().flex().flex_col().child(chip);
        if open {
            let mut list = div()
                .min_w(px(220.0))
                .p(px(4.0))
                .rounded_md()
                .bg(hx.surface2)
                .border_1()
                .border_color(hx.border2)
                .flex()
                .flex_col()
                .on_mouse_down_out(cx.listener(|ws, ev: &MouseDownEvent, _, cx| {
                    if ws.ready_menu_press.take() != Some(ev.position) {
                        ws.ready_menu = false;
                        cx.notify();
                    }
                }));
            for pair in worktrees::ready_pairs() {
                let repo = repo.to_string();
                let id = pair.id;
                list = list.child(
                    div()
                        .id(gpui::SharedString::from(format!("hooks-ready-{id}")))
                        .flex()
                        .flex_col()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover))
                        .child(div().text_xs().text_color(hx.tx0).child(pair.label))
                        .child(div().text_xs().text_color(hx.tx2).child(pair.hint))
                        .on_click(cx.listener(move |ws, _, window, cx| {
                            ws.choose_ready_pair(&repo, id, false, window, cx);
                        })),
                );
            }
            col = col.child(crate::workspace::dropdown(list, crate::workspace::DropAlign::Right));
        }
        col.into_any_element()
    }

    /// Chrome above the editor when editing a project hook script: pick
    /// Setup, Teardown, Start or Stop without exposing TOML. On Start, the
    /// project's Start with the task switch.
    fn render_hooks_bar(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(edit) = self.hooks_edit.clone() else {
            return div();
        };
        let (repo, phase) = (edit.repo, edit.phase);
        let chip = |id: &'static str,
                    label: &'static str,
                    active: bool,
                    repo: String,
                    next_phase: HookScriptPhase| {
            div()
                .id(id)
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .text_color(if active { hx.tx0 } else { hx.tx2 })
                .bg(if active { hx.surface } else { hx.bg1 })
                .border_1()
                .border_color(if active { hx.accent } else { hx.border })
                .cursor_pointer()
                .hover(|d| d.bg(hx.surface_hover))
                .child(label)
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.open_project_hooks(&repo, next_phase, window, cx);
                }))
        };
        let clear_repo = repo.clone();

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(32.0))
            .px_3()
            .bg(hx.bg1)
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .text_xs()
                    .font_family(hx.font_mono)
                    .text_color(hx.tx2)
                    .child(format!("{repo} scripts")),
            )
            .child(div().flex_1())
            .child(chip(
                "hooks-setup",
                "Setup",
                phase == HookScriptPhase::Setup,
                repo.clone(),
                HookScriptPhase::Setup,
            ))
            .child(chip(
                "hooks-teardown",
                "Teardown",
                phase == HookScriptPhase::Teardown,
                repo.clone(),
                HookScriptPhase::Teardown,
            ))
            .child(chip(
                "hooks-start",
                "Start",
                phase == HookScriptPhase::Start,
                repo.clone(),
                HookScriptPhase::Start,
            ))
            .child(chip(
                "hooks-stop",
                "Stop",
                phase == HookScriptPhase::Stop,
                repo.clone(),
                HookScriptPhase::Stop,
            ))
            .when(phase == HookScriptPhase::Start, |d| {
                let on = self.envs.settings.start_with_task(&repo);
                let has_start = self.envs.has_start.get(&repo).copied().unwrap_or(false);
                let toggle_repo = repo.clone();
                d.child(
                    div()
                        .id("hooks-start-with-task")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .text_color(if on { hx.tx0 } else { hx.tx2 })
                        .bg(if on { hx.surface } else { hx.bg1 })
                        .border_1()
                        .border_color(if on { hx.green } else { hx.border })
                        .cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover))
                        .tooltip(tip(start_with_task_tip(has_start)))
                        .child(if on { "\u{2713} Start with the task" } else { "Start with the task" })
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            ws.env_toggle_start_with_task(&toggle_repo, cx);
                        })),
                )
            })
            .when(
                !edit.legacy && matches!(phase, HookScriptPhase::Start | HookScriptPhase::Stop),
                |d| d.child(self.render_ready_made(hx, &repo, cx)),
            )
            // A ready-made start and stop pair to start from.
            .when(
                !edit.legacy && matches!(phase, HookScriptPhase::Start | HookScriptPhase::Stop),
                |d| {
                    d.children(worktrees::READY_MADE.iter().map(|pair| {
                        let pair_repo = repo.clone();
                        div()
                            .id(gpui::SharedString::from(format!("hooks-use-{}", pair.key)))
                            .px_1p5()
                            .py_0p5()
                            .rounded_md()
                            .text_xs()
                            .text_color(hx.tx1)
                            .border_1()
                            .border_color(hx.border)
                            .cursor_pointer()
                            .tooltip(tip(script_pair_tooltip(pair)))
                            .hover(|h| h.bg(hx.surface_hover))
                            .child(format!("Use {} scripts", pair.label))
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                ws.use_script_pair(&pair_repo, pair, window, cx);
                            }))
                    }))
                },
            )
            .child(
                div()
                    .id("hooks-clear")
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(hx.red)
                    .border_1()
                    .border_color(hx.border)
                    .cursor_pointer()
                    .tooltip(tip("Remove this project's scripts"))
                    .hover(|h| h.bg(hx.surface_hover))
                    .child("Clear")
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        ws.request_removal(Removal::HookScripts(clear_repo.clone()), cx);
                    })),
            )
            .child(
                div()
                    .id("hooks-done")
                    .ml_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_md()
                    .text_xs()
                    .text_color(hx.tx1)
                    .border_1()
                    .border_color(hx.border)
                    .cursor_pointer()
                    .tooltip(tip("Leave hooks editor and restore the project file tree"))
                    .hover(|h| h.bg(hx.surface_hover))
                    .child("Done")
                    .on_click(cx.listener(|ws, _, window, cx| {
                        ws.exit_hooks_edit(window, cx);
                    })),
            )
    }

    pub(crate) fn render_empty_center(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(hx.bg0)
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx1)
                    .child("No project open"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(hx.tx2)
                    .child("Open a git repository to start orchestrating worktrees."),
            )
            .child(
                div()
                    .id("empty-add")
                    .mt_2()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(tint(hx.accent, 0.16))
                    .text_sm()
                    .text_color(hx.accent)
                    .cursor_pointer()
                    .hover(|d| d.bg(tint(hx.accent, 0.24)))
                    .on_click(cx.listener(|ws, _, window, cx| ws.add_project(window, cx)))
                    .child("＋ Add a project"),
            )
    }

    /// What a tab shows: its kind's icon and its name ([`tab_label`]:
    /// "Shell", "Claude", "Editor"), taken from what the tab *is* rather
    /// than from its stored title. The stored title is whatever the tab was
    /// created with ("claude", "❯_ shell") and is kept as is in saved panes.
    fn tab_face(&self, hx: &HarnessTheme, tab: &Tab, active: bool) -> (AnyElement, String) {
        match (&tab.content, &tab.agent) {
            (TabContent::Terminal(_), Some(kind)) => (agent_icon(kind, 15.0), tab_label(tab)),
            // Includes an agent tab restored after its session died: it
            // comes back as a plain shell, and is named for what it is now.
            (TabContent::Terminal(_), None) => {
                (kind_icon(hx, LookKind::Shell, 14.0), tab_label(tab))
            }
            (TabContent::Editor(_), _) => (kind_icon(hx, LookKind::Editor, 14.0), tab_label(tab)),
            (TabContent::Diff, _) => (kind_icon(hx, LookKind::Diff, 14.0), tab_label(tab)),
            // The ＋ menu's pi chat row wears the same mark.
            (TabContent::Chat(_), _) => (agent_icon(&AgentKind::Pi, 15.0), tab_label(tab)),
            (TabContent::Browser(_), _) => {
                (kind_icon(hx, LookKind::Browser, 14.0), tab_label(tab))
            }
            // A file tab is a view into zed, so it wears the Editor's mark,
            // with the file's own name.
            (TabContent::File { .. }, _) => {
                (kind_icon(hx, LookKind::Editor, 14.0), tab_label(tab))
            }
            (TabContent::ReviewOverview(_), _) => {
                let icon = svg()
                    .path(::ui::IconName::ListTodo.path())
                    .size(px(14.0))
                    .text_color(if active { hx.accent } else { hx.tx2 })
                    .into_any_element();
                (icon, tab_label(tab))
            }
            // The sidebar's Factories mark, drawn like the overview's.
            (TabContent::Factory, _) => {
                let icon = svg()
                    .path("icons/oo/factory.svg")
                    .size(px(14.0))
                    .text_color(if active { hx.accent } else { hx.tx2 })
                    .into_any_element();
                (icon, tab_label(tab))
            }
        }
    }

    /// One tab button, with a close affordance. The pinned Factory tab has
    /// none, and can't be dragged; a tab dropped on it lands after it
    /// ([`Self::move_tab`]).
    pub(crate) fn render_tab(
        &self,
        hx: &HarnessTheme,
        tab: &Tab,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = tab.id;
        let close_id = tab.id;
        let resolved = self.resolve();
        // This tab's own agent is working: the sidebar's RUNNING spinner,
        // on the same clock, so with several agents in one task or project
        // you can see which of them is busy.
        let (look, caption) = match (&tab.agent, &resolved) {
            (Some(kind), Some(r)) => {
                let (look, caption) = self.agent_tab_look(&r.path, tab.id, kind);
                // A working tab spins, and one whose question is open shows
                // it; any other wait is the sidebar's to say (and its
                // notification's).
                match look {
                    Look::Working(_) | Look::Asking => (look, caption),
                    _ => (Look::Rest, None),
                }
            }
            _ => (Look::Rest, None),
        };
        let running = tab_running(look != Look::Rest, overview_running(tab));
        // A generating Review Overview has nothing to report but the arc.
        let look = if look == Look::Rest { Look::Working(None) } else { look };
        let spin_t = self.anim_secs();
        let key = resolved.map(|r| r.key).unwrap_or_default();
        let remote_on = self.remote_is_marked(&key, tab.id);
        let remote_dot_alpha = self.remote_dot_opacity();
        let remote_menu = Self::remote_tab_kind(tab).is_some();
        let drag_key = key.clone();
        let drop_key = key;
        let onto = tab.id;
        let pinned = tab.pinned();
        let (icon, label) = self.tab_face(hx, tab, active);
        // An `oo` helper: "helper of <caller>".
        let helper_of = tab
            .agent
            .as_ref()
            .and_then(|_| self.oo_helper_tooltip(tab.id));
        let ghost_label = label.clone();
        let ghost_theme = hx.clone();
        let hover_bg = hx.surface_hover;
        let group = gpui::SharedString::from(format!("tab-{}", tab.id));
        div()
            .id(("tab", tab.id as usize))
            .group(group.clone())
            .flex()
            .items_center()
            // Same icon slot and gap as the ＋ menu's rows, so a tab reads as
            // the item it was opened from.
            .gap_2()
            .h(px(26.0))
            .pl_1()
            // The pinned Factory tab has no × after its label: as much room
            // after the label as before the icon (`pl_1` plus the icon
            // slot's 5px side), so the tab doesn't end tight on its text.
            .when(pinned, |d| d.pr(px(9.0)))
            .when(!pinned, |d| d.pr_1p5())
            .rounded_md()
            // Every tab carries the 1px border, transparent unless active. Only
            // the active one had it, so switching tabs made the newly active
            // tab 2px wider and nudged every tab after it sideways — the strip
            // visibly jittered on each click.
            .border_1()
            .border_color(if active {
                hx.border
            } else {
                Rgba {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }
            })
            .when(active, |d| d.bg(hx.bg0))
            // The UI face, like the rest of the chrome: the labels are names,
            // not code, and monospace here was the one place it stood out.
            .text_xs()
            .text_color(if active { hx.tx0 } else { hx.tx2 })
            .when(
                matches!(&tab.content, TabContent::File { preview: true, .. }),
                |d| d.italic(),
            )
            .child(tab_icon_slot(icon))
            // After the icon: the mark says which agent, the spinner that it
            // is working.
            .when(running, |d| {
                d.child(tab_running_spinner(hx, tab.id, look, caption, spin_t))
            })
            .when(remote_menu, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        ws.tab_context_menu = Some((id, ev.position.x));
                        cx.notify();
                    }),
                )
            })
            .cursor_pointer()
            .hover(|d| d.text_color(hx.tx1))
            .on_click(cx.listener(move |ws, ev: &gpui::ClickEvent, window, cx| {
                ws.activate_tab(id, window, cx);
                // Match Zed: double-click pins a preview tab.
                if ev.click_count() > 1 {
                    ws.pin_file_tab(id, window, cx);
                }
            }))
            // The ghost that follows the cursor. gpui wants a real view here, so
            // it is a one-off entity rendering this tab's own label — a generic
            // rectangle would not say which tab is moving.
            .when(!pinned, |d| {
                d.on_drag(DraggedTab { key: drag_key, id }, move |_, _, _, cx| {
                    let label = ghost_label.clone();
                    let hx = ghost_theme.clone();
                    cx.new(|_| DragGhost { label, hx })
                })
            })
            .drag_over::<DraggedTab>(move |d, _, _, _| d.bg(hover_bg))
            .on_drop(cx.listener(move |ws, dragged: &DraggedTab, _, cx| {
                // Same worktree only — see DraggedTab's note.
                if dragged.key != drop_key {
                    return;
                }
                ws.move_tab(&drop_key, dragged.id, onto, cx);
                cx.notify();
            }))
            .when(remote_on, |d| {
                d.child(
                    div()
                        .id(("tab-remote", tab.id as usize))
                        .flex_none()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(hx.accent)
                        .opacity(remote_dot_alpha)
                        .tooltip(tip("Remote control on")),
                )
            })
            .child(label)
            .when_some(helper_of, |d, of| d.tooltip(tip(of)))
            .when(!pinned, |d| d.child(
                div()
                    .id(("tab-close", tab.id as usize))
                    .px_1()
                    .rounded_sm()
                    .text_color(hx.tx2)
                    .cursor_pointer()
                    .tooltip(tip("Close tab"))
                    // On the active tab, and on whichever one is hovered: an ×
                    // on every tab was as loud as the labels themselves. It is
                    // only faded, so the tab keeps its width.
                    .when(!active, |d| {
                        d.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
                    })
                    .hover(|d| d.bg(hx.surface).text_color(hx.red))
                    .child("×")
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.request_close_tab(close_id, window, cx);
                        // Otherwise the click also selects the tab being closed.
                        cx.stop_propagation();
                    })),
            ))
    }

    /// The single `+` that opens the new-tab menu (§3.4).
    ///
    /// One affordance rather than one button per kind: the strip already
    /// carries the worktree's tabs, and four permanent `＋x` buttons competed
    /// with them for both space and attention.
    pub(crate) fn render_new_tab_button(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("new-tab")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(22.0))
            .w(px(24.0))
            .ml_1()
            .rounded_md()
            .text_xs()
            .text_color(hx.tx2)
            .cursor_pointer()
            .tooltip(tip("New tab"))
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .child("＋")
            .on_click(cx.listener(|ws, ev: &gpui::ClickEvent, _, cx| {
                // Anchor under the button that was clicked, so the menu lands
                // wherever the strip has scrolled to.
                ws.tab_menu = Some(ev.position().x);
                cx.notify();
            }))
    }

    /// The `✓ N finished ▾` chip after the pinned tabs: `n` finished stage
    /// tabs folded out of the strip. It opens their menu
    /// ([`Self::render_folded_tabs_menu`]).
    fn render_folded_tabs_chip(
        &self,
        hx: &HarnessTheme,
        n: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.folded_tabs_menu.is_some();
        let label = format!("✓ {n} finished");
        div()
            .id("folded-tabs")
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(26.0))
            .px_2()
            .rounded_md()
            .text_xs()
            .text_color(if open { hx.tx1 } else { hx.tx2 })
            .when(open, |d| d.bg(hx.surface))
            .cursor_pointer()
            // No tooltip while the menu is open: it would sit over the
            // menu's top edge (gpui drops a showing one with its builder).
            .when(!open, |d| d.tooltip(tip("Finished stage tabs")))
            .hover(|d| d.bg(hx.surface).text_color(hx.tx1))
            .child(label)
            .child("▾")
            .on_click(cx.listener(|ws, ev: &gpui::ClickEvent, _, cx| {
                // Anchored where it was clicked, like the ＋ menu.
                ws.folded_tabs_menu = Some(ev.position().x);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The `✓ N finished` chip's menu, at `x` (kept inside the window): a
    /// row per folded tab in tab order, with its agent's mark, its stage
    /// (`self_review #2` when the run tried it more than once) and how long
    /// the attempt took when its run is known; then **Close finished tabs**.
    /// A row shows its tab; while active it is drawn at its own place.
    pub(crate) fn render_folded_tabs_menu(
        &self,
        hx: &HarnessTheme,
        x: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const MENU_W: f32 = 240.0;
        let max_left = f32::from(window.viewport_size().width) - MENU_W - 8.0;
        let x = px(f32::from(x).min(max_left).max(8.0));
        // Same container and mouse-down swallow as `render_tab_menu`.
        let menu = div()
            .absolute()
            .left(x)
            .top(self.tab_menu_top())
            .w(px(MENU_W))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            );
        let Some(r) = self.resolve() else {
            return menu;
        };
        let Some(pane) = self.panes.get(&r.key) else {
            return menu;
        };
        // The rows scroll when a long run leaves more than fit below the
        // strip; the divider and Close finished tabs stay pinned under them.
        const PINNED_H: f32 = 48.0;
        let rows_max_h = (f32::from(window.viewport_size().height)
            - f32::from(self.tab_menu_top())
            - PINNED_H
            - 16.0)
            .max(64.0);
        let mut rows = div()
            .id("folded-tabs-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(rows_max_h))
            .overflow_y_scroll();
        for (id, folded) in self.pane_folded_tabs(&r.key, pane) {
            let Some(tab) = pane.tabs.iter().find(|t| t.id == id) else {
                continue;
            };
            let (icon, _) = self.tab_face(hx, tab, false);
            let took = folded
                .took_secs
                .map(crate::workspace::factory_board::elapsed_text)
                .unwrap_or_default();
            rows = rows.child(
                menu_row(hx, format!("folded-tab-{id}"), icon, folded.label(), took).on_click(
                    cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.folded_tabs_menu = None;
                        ws.activate_tab(id, window, cx);
                    }),
                ),
            );
        }
        menu.child(rows).child(div().mx_1().my_0p5().h(px(1.0)).bg(hx.border)).child(
            menu_row(
                hx,
                "folded-tabs-close".to_string(),
                div().into_any_element(),
                "Close finished tabs".to_string(),
                String::new(),
            )
            .on_click(cx.listener(|ws, _, window, cx| {
                cx.stop_propagation();
                ws.folded_tabs_menu = None;
                ws.close_folded_tabs(window, cx);
                cx.notify();
            })),
        )
    }

    /// The inline-comment popover, anchored beside the line it belongs to.
    ///
    /// A popover rather than a panel at the bottom: a comment is about one
    /// line, and reading it fifty rows away makes you hunt for what it means.
    pub(crate) fn render_comment_popover(
        &self,
        hx: &HarnessTheme,
        draft: &CommentDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const W: f32 = 320.0;
        // Open away from the nearer edge. The dock is on the right, so a gutter
        // click there must open leftward — but in a tab the diff can sit
        // anywhere, and opening left of a left-hand click would run off-window.
        let window_width = f32::from(window.viewport_size().width);
        let anchor_x = f32::from(draft.at.x);
        let left = if anchor_x > window_width / 2.0 {
            (anchor_x - W - 14.0).max(8.0)
        } else {
            (anchor_x + 14.0).min((window_width - W - 8.0).max(8.0))
        };
        let top = (f32::from(draft.at.y) - 12.0).max(48.0);
        let existing = self
            .resolve()
            .and_then(|r| self.review.get(&r.key, &draft.file, draft.line))
            .is_some();
        let file_label = draft
            .file
            .rsplit('/')
            .next()
            .unwrap_or(&draft.file)
            .to_string();

        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(W))
            .rounded_lg()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .flex()
            .flex_col()
            .overflow_hidden()
            // Typing in the popover must not count as "clicked outside".
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            // Header: what this comment is attached to.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(hx.bg1)
                    .border_b_1()
                    .border_color(hx.border)
                    .child(div().text_xs().text_color(hx.amber).child("▸"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_family(hx.font_mono)
                            .text_color(hx.tx0)
                            .overflow_hidden()
                            .child(file_label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(hx.font_mono)
                            .text_color(hx.tx2)
                            .child(format!("line {}", draft.line)),
                    ),
            )
            // Body: the text field. The editor carries its own placeholder,
            // caret, and selection; the wrapper routes confirm/cancel.
            .child(
                div()
                    .key_context("HarnessInput")
                    .on_action(cx.listener(Self::confirm_comment))
                    .on_action(cx.listener(Self::cancel_comment))
                    .min_h(px(56.0))
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(hx.tx0)
                    .child(draft.editor.clone()),
            )
            // Footer: the two things you can do, and how.
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(hx.bg1)
                    .border_t_1()
                    .border_color(hx.border)
                    .child(div().text_xs().text_color(hx.tx2).child(if existing {
                        "clear the text to delete"
                    } else {
                        "goes to the agent with the review"
                    }))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .font_family(hx.font_mono)
                            .child(div().text_color(hx.tx2).child("esc"))
                            .child(div().text_color(hx.accent).child("⏎ save")),
                    ),
            )
    }

    /// The remote-controllable kind of a tab: terminals only.
    pub(crate) fn remote_tab_kind(tab: &Tab) -> Option<TabKind> {
        match (&tab.content, &tab.agent) {
            (TabContent::Terminal(_), Some(a)) => Some(TabKind::Agent(a.clone())),
            (TabContent::Terminal(_), None) => Some(TabKind::Shell),
            _ => None,
        }
    }

    /// The remote item for a tab in the current worktree; `None` when the tab
    /// is gone (closed, or another worktree is selected) or has no item.
    pub(crate) fn tab_context_item(
        &self,
        tab_id: u64,
    ) -> Option<(&'static str, Option<&'static str>)> {
        let key = self.resolve()?.key;
        let kind = self
            .panes
            .get(&key)?
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(Self::remote_tab_kind)?;
        remote_menu_item(&kind, self.remote_is_marked(&key, tab_id))
    }

    /// Right-click menu on a Shell/Agent tab: allow / stop remote control.
    pub(crate) fn render_tab_context_menu(
        &self,
        hx: &HarnessTheme,
        tab_id: u64,
        x: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = self.tab_context_item(tab_id);
        // Same container + mouse-down swallow as `render_tab_menu`: the
        // backdrop dismisses on mouse-down, which would eat the item's click.
        let mut menu = div()
            .absolute()
            .left(x)
            .top(self.tab_menu_top())
            .w(px(220.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            );
        if let Some((label, warning)) = item {
            menu = menu.child(
                div()
                    .id("tabctx-remote")
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .text_color(hx.tx1)
                    .cursor_pointer()
                    .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
                    .child(label)
                    .children(warning.map(|w| div().text_color(hx.tx2).child(w)))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.tab_context_menu = None;
                        let key = ws.resolve().map(|r| r.key).unwrap_or_default();
                        ws.remote_toggle_mark(&key, tab_id, cx);
                        let now = ws.remote_is_marked(&key, tab_id);
                        let other =
                            ws.remote.serve == crate::workspace::remote::RemoteServe::OtherBuild;
                        if let Some(n) = mark_note(ws.remote.file.enabled, other, now) {
                            ws.set_note(n.to_string());
                        }
                        cx.notify();
                    })),
            );
        }
        menu
    }

    /// The popup listing what can be opened in this worktree.
    pub(crate) fn render_tab_menu(
        &self,
        hx: &HarnessTheme,
        x: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let agent = self.resolve().and_then(|r| r.agent_kind);
        let mut menu = div()
            .absolute()
            .left(x)
            // Just below the top bar + tab strip.
            .top(self.tab_menu_top())
            .w(px(190.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .gap_1()
            // Swallow mouse-DOWN inside the menu. The dismiss backdrop listens
            // on mouse-down, and a click is down-then-up: without this the
            // backdrop closed the menu on the way down and the item's on_click
            // never fired on the way up. That is why ＋ → Editor did nothing.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            );
        let pi_enabled = !self
            .prefs
            .agents
            .get(AgentKind::Pi.as_str())
            .is_some_and(|p| p.disabled);
        let entries = tab_menu_entries(
            &self.prefs,
            self.prefs.diff_location == DiffLocation::Tab,
            // The chat tab is pi's RPC surface specifically — approvals as UI,
            // session capture for training (§4.4) — so it appears only for
            // worktrees and only while pi is enabled.
            agent.is_some() && pi_enabled,
        );
        // Every enabled agent shows on any selection (D8 revised: main
        // included) — a worktree's recorded default merely decides which
        // signal the status pill trusts first.
        for entry in entries {
            menu = match entry {
                MenuEntry::Kind(TabKind::Shell) => menu.child(self.tab_menu_row(
                    hx,
                    "tabmenu-Shell".to_string(),
                    kind_icon(hx, LookKind::Shell, 14.0),
                    "Shell".to_string(),
                    crate::shortcuts::global_label("cmd-t"),
                    TabKind::Shell,
                    cx,
                )),
                MenuEntry::Kind(TabKind::Editor) => menu.child(self.tab_menu_row(
                    hx,
                    "tabmenu-Editor".to_string(),
                    kind_icon(hx, LookKind::Editor, 14.0),
                    "Editor".to_string(),
                    crate::shortcuts::global_label("cmd-e"),
                    TabKind::Editor,
                    cx,
                )),
                // Only in Tab mode: in Dock mode the dock IS the surface, and
                // a tab showing the same review is the duplicate the setting
                // exists to avoid.
                MenuEntry::Kind(TabKind::Diff) => menu.child(self.tab_menu_row(
                    hx,
                    "tabmenu-Diff".to_string(),
                    kind_icon(hx, LookKind::Diff, 14.0),
                    "Diff".to_string(),
                    "",
                    TabKind::Diff,
                    cx,
                )),
                MenuEntry::Kind(TabKind::Browser) => menu.child(self.tab_menu_row(
                    hx,
                    "tabmenu-Browser".to_string(),
                    kind_icon(hx, LookKind::Browser, 14.0),
                    "Browser".to_string(),
                    "",
                    TabKind::Browser,
                    cx,
                )),
                // Not menu entries; `tab_menu_entries` never yields them.
                MenuEntry::Kind(_) => menu,
                MenuEntry::Separator(label) => menu
                    .child(div().mx_1().my_0p5().h(px(1.0)).bg(hx.border))
                    .child(
                        div()
                            .px_2()
                            .pt_0p5()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx2)
                            .child(label.to_uppercase()),
                    ),
                MenuEntry::Agent(kind) => menu.child(self.tab_menu_item_agent(hx, &kind, cx)),
                MenuEntry::PiChat => menu.child(self.tab_menu_row(
                    hx,
                    "tabmenu-pi-chat".to_string(),
                    agent_icon(&AgentKind::Pi, 15.0),
                    "pi chat".to_string(),
                    crate::shortcuts::global_label("cmd-shift-c"),
                    TabKind::Chat,
                    cx,
                )),
            };
        }
        menu
    }

    /// One row of the ＋ menu: a fixed-width icon slot, the label, and the
    /// shortcut on the right. Every row shares this shape, so text glyphs
    /// (`❯_`, `{ }`) and agent logos — different widths — still start their
    /// labels at the same x.
    #[allow(clippy::too_many_arguments)]
    fn tab_menu_row(
        &self,
        hx: &HarnessTheme,
        id: String,
        icon: AnyElement,
        label: String,
        shortcut: &str,
        kind: TabKind,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        menu_row(hx, id, icon, label, shortcut.to_string())
            .on_click(cx.listener(move |ws, _, window, cx| {
                cx.stop_propagation();
                ws.tab_menu = None;
                ws.open_tab(kind.clone(), window, cx);
            }))
    }

    /// A ＋ menu row with the agent's brand mark.
    pub(crate) fn tab_menu_item_agent(
        &self,
        hx: &HarnessTheme,
        agent: &AgentKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.tab_menu_row(
            hx,
            format!("tabmenu-agent-{}", agent.as_str()),
            agent_icon(agent, 15.0),
            agent_display(agent),
            "",
            TabKind::Agent(agent.clone()),
            cx,
        )
    }
}

/// The look of one row of the strip's menus (＋ and `✓ N finished`): a
/// fixed-width icon slot, the label, and `aside` (a shortcut, a duration)
/// on the right. Each menu adds its own click.
fn menu_row(
    hx: &HarnessTheme,
    id: String,
    icon: AnyElement,
    label: String,
    aside: String,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::SharedString::from(id))
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .text_sm()
        .text_color(hx.tx1)
        .cursor_pointer()
        .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
        .child(tab_icon_slot(icon))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .child(div().flex_none().text_xs().text_color(hx.tx2).child(aside))
}

/// The fixed-width slot an item's icon sits in, in the ＋ menu and on tabs.
/// Text glyphs (`❯_`, `{ }`) and agent logos are different widths; centred in
/// one slot, the labels after them all start at the same x.
fn tab_icon_slot(icon: AnyElement) -> gpui::Div {
    div()
        .flex_none()
        .w(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .child(icon)
}

/// The tooltip of the hooks editor's chip for `pair`.
fn script_pair_tooltip(pair: &worktrees::ScriptPair) -> String {
    format!(
        "Replace start and stop with a ready-made pair that runs the environment on {}",
        pair.runs_on
    )
}

/// The Start with the task chip's tooltip: built-in environments never
/// start on their own, so a project without start scripts says so.
pub(crate) fn start_with_task_tip(has_start: bool) -> &'static str {
    if has_start {
        "Start this project's environment when a task is created or restored, once its setup succeeds"
    } else {
        "Start this project's environment when a task is created or restored, once its setup succeeds. \
         Projects without start scripts do not start with the task."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_with_the_task_tip_says_projects_without_scripts_do_not_start() {
        assert!(!start_with_task_tip(true).contains("without start scripts"));
        assert!(start_with_task_tip(false).ends_with("Projects without start scripts do not start with the task."));
    }

    #[test]
    fn the_sbx_chip_says_what_it_replaces() {
        assert_eq!(
            script_pair_tooltip(&worktrees::SBX),
            "Replace start and stop with a ready-made pair that runs the environment on Docker Sandboxes"
        );
    }

    #[test]
    fn factory_bar_opens_the_tab() {
        // Open in Factory: the task's own Factory tab on the bar's run, not
        // the Factory page.
        assert_eq!(
            bar_click(BarShow::Open, "t", "run-1"),
            FactoryTabOpen {
                task_id: "t".into(),
                run_id: "run-1".into(),
                focus_answer: false,
                review: false,
            }
        );
        // Answer: the same tab, its answer box focused.
        assert_eq!(
            bar_click(BarShow::Answer, "t", "run-1"),
            FactoryTabOpen {
                task_id: "t".into(),
                run_id: "run-1".into(),
                focus_answer: true,
                review: false,
            }
        );
        // Review: the same tab, the stage waiting on approval open.
        assert_eq!(
            bar_click(BarShow::Review, "t", "run-1"),
            FactoryTabOpen {
                task_id: "t".into(),
                run_id: "run-1".into(),
                focus_answer: false,
                review: true,
            }
        );
    }
}
