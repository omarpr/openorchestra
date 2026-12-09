use std::{collections::HashSet, io, path::PathBuf};

use chrono::{DateTime, Datelike, Local, NaiveTime, Timelike, Weekday};
use editor::Editor;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};

use super::{
    factory_record::{copy_button, new_markdown, record_markdown_style, refresh_markdown},
    factory_view::fv_button,
    new_task::task_input,
};
use crate::theme::{HarnessTheme, tint};
use crate::workspace::{
    HarnessWorkspace,
    factory_board::link_opens,
    factory_schedules::{Cadence, Outcome, Schedule, ScheduleBook, ScheduleEdit, ScheduleSpec},
    render::selected_row_bg,
    tip,
};
use worktrees::AgentKind;

/// Brief body font size in Markdown mode.
const BRIEF_TEXT_PX: f32 = 13.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Project,
    Workflow,
    Cadence,
    Hour,
    Minute,
}

struct Draft {
    id: Option<u64>,
    name: Entity<Editor>,
    base: Entity<Editor>,
    time: NaiveTime,
    brief: Entity<Editor>,
    repo: Option<PathBuf>,
    workflow: Option<String>,
    legacy_agent: Option<AgentKind>,
    cadence: Cadence,
    choice: Option<Choice>,
    preview: bool,
    preview_doc: Option<Entity<markdown::Markdown>>,
}

pub(in crate::workspace) struct SchedulesView {
    focus: FocusHandle,
    book: ScheduleBook,
    selected: Option<u64>,
    draft: Option<Draft>,
    error: Option<String>,
    /// Render the schedule brief as formatted Markdown (`true`) or plain text (`false`).
    brief_markdown: bool,
    /// Schedules whose brief card is collapsed while viewing details.
    collapsed_briefs: HashSet<u64>,
    /// Cached Markdown entity for the currently selected schedule's brief.
    brief_doc: Option<Entity<markdown::Markdown>>,
}

impl SchedulesView {
    fn sync_brief_doc(&mut self, cx: &mut App) {
        let text = self
            .selected
            .and_then(|id| self.book.schedules.iter().find(|s| s.id == id))
            .map(|s| s.spec.brief.as_str());
        match (text, &self.brief_doc) {
            (Some(text), Some(doc)) => refresh_markdown(doc, text, cx),
            (Some(text), None) => self.brief_doc = Some(new_markdown(text, cx)),
            (None, _) => self.brief_doc = None,
        }
    }
}

impl HarnessWorkspace {
    pub(in crate::workspace) fn open_schedules_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_factory_view(cx);
        self.take_workflows_view();
        self.show_center_page_section();
        if self.schedules_view.is_none() {
            self.reload_scheduled_workflows();
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let (book, error) = match ScheduleBook::read(&self.data_dir) {
                Ok(book) => (book, None),
                Err(e) => (ScheduleBook::default(), Some(e.to_string())),
            };
            let mut view = SchedulesView {
                focus,
                selected: book.schedules.first().map(|s| s.id),
                book,
                draft: None,
                error,
                brief_markdown: true,
                collapsed_briefs: HashSet::new(),
                brief_doc: None,
            };
            view.sync_brief_doc(cx);
            self.schedules_view = Some(view);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn focus_schedules_view(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(view) = &self.schedules_view else {
            return false;
        };
        if !view.focus.contains_focused(window, cx) {
            window.focus(&view.focus, cx);
        }
        true
    }

    pub(in crate::workspace) fn update_schedules_view(
        &mut self,
        book: &ScheduleBook,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.schedules_view.as_mut() else {
            return;
        };
        if &view.book != book {
            view.book = book.clone();
            if view
                .selected
                .is_none_or(|id| !book.schedules.iter().any(|s| s.id == id))
            {
                view.selected = book.schedules.first().map(|s| s.id);
            }
            view.sync_brief_doc(cx);
            cx.notify();
        }
    }

    fn schedule_error(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        if let Some(view) = self.schedules_view.as_mut() {
            view.error = Some(error.to_string());
            cx.notify();
        }
    }

    fn select_schedule(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_schedule_edit(window, cx);
        if let Some(view) = self.schedules_view.as_mut() {
            view.selected = Some(id);
            view.sync_brief_doc(cx);
        }
        cx.notify();
    }

    fn edit_schedule(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.schedules_view.as_mut() else {
            return;
        };
        let spec = id
            .and_then(|id| view.book.schedules.iter().find(|s| s.id == id))
            .map(|s| &s.spec);
        let repo = self.data.repos.first();
        let draft = Draft {
            id,
            name: field(
                spec.map_or("", |s| &s.name),
                "e.g. Nightly dependency audit",
                false,
                window,
                cx,
            ),
            base: field(
                spec.map_or_else(
                    || repo.map_or("", |r| r.compare_ref.as_str()),
                    |s| &s.base_ref,
                ),
                "e.g. main or origin/main",
                false,
                window,
                cx,
            ),
            time: spec.map_or(NaiveTime::from_hms_opt(9, 0, 0).unwrap(), |s| s.time),
            brief: field(
                spec.map_or("", |s| &s.brief),
                "Describe what the Factory should do on each run… Markdown supported",
                true,
                window,
                cx,
            ),
            repo: spec
                .map(|s| s.repo.clone())
                .or_else(|| repo.map(|r| r.repo_root.clone())),
            workflow: spec
                .map(|s| s.workflow.clone())
                .or_else(|| self.factory.workflows.first().map(|w| w.name.clone())),
            legacy_agent: spec.and_then(|s| s.legacy_agent.clone()),
            cadence: spec.map_or_else(Cadence::default, |s| s.cadence),
            choice: None,
            preview: false,
            preview_doc: None,
        };
        window.focus(&draft.name.focus_handle(cx), cx);
        view.draft = Some(draft);
        view.error = None;
        cx.notify();
    }

    fn set_draft_preview(&mut self, preview: bool, cx: &mut Context<Self>) {
        let Some(draft) = self.schedules_view.as_mut().and_then(|v| v.draft.as_mut()) else {
            return;
        };
        draft.preview = preview;
        if preview {
            let text = draft.brief.read(cx).text(cx);
            match &draft.preview_doc {
                Some(doc) => refresh_markdown(doc, &text, cx),
                None => draft.preview_doc = Some(new_markdown(&text, cx)),
            }
        }
        cx.notify();
    }

    fn cancel_schedule_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.schedules_view.as_mut() {
            view.draft = None;
            view.error = None;
            window.focus(&view.focus, cx);
            cx.notify();
        }
    }

    fn persist_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_scheduled_workflows();
        let Some(draft) = self.schedules_view.as_ref().and_then(|v| v.draft.as_ref()) else {
            return;
        };
        let editing = draft.id;
        let result = self.schedule_spec(draft, cx).and_then(|spec| {
            let mut edit = open_edit(&self.data_dir).map_err(|e| e.to_string())?;
            let id = edit
                .book
                .save_spec(editing, spec, Local::now().naive_local())
                .map_err(|e| e.to_string())?;
            edit.save().map_err(|e| e.to_string())?;
            Ok((id, edit.book))
        });
        match result {
            Ok((id, book)) => {
                self.cancel_schedule_edit(window, cx);
                if let Some(view) = self.schedules_view.as_mut() {
                    view.selected = Some(id);
                }
                self.update_schedules_view(&book, cx);
                if let Some(view) = self.schedules_view.as_mut() {
                    view.sync_brief_doc(cx);
                }
                cx.notify();
            }
            Err(e) => self.schedule_error(e, cx),
        }
    }

    fn schedule_spec(&self, draft: &Draft, cx: &App) -> Result<ScheduleSpec, String> {
        let read = |editor: &Entity<Editor>| editor.read(cx).text(cx).trim().to_string();
        let name = read(&draft.name);
        let base_ref = read(&draft.base);
        let brief = read(&draft.brief);
        if name.is_empty() || brief.is_empty() {
            return Err("Enter a name and a task brief.".into());
        }
        let repo = draft
            .repo
            .clone()
            .filter(|path| self.data.repos.iter().any(|r| &r.repo_root == path))
            .ok_or("Choose an active project.")?;
        if !self.manager.git().ref_exists(&repo, &base_ref) {
            return Err("Enter a base branch that exists in this project.".into());
        }
        let workflow = draft.workflow.clone().ok_or("Choose a workflow.")?;
        self.workflow_task_agent(&workflow, draft.legacy_agent.as_ref())?;
        Ok(ScheduleSpec {
            name,
            repo,
            base_ref,
            workflow,
            legacy_agent: draft.legacy_agent.clone(),
            brief,
            cadence: draft.cadence,
            time: draft.time,
        })
    }

    fn pause_schedule(&mut self, id: u64, cx: &mut Context<Self>) {
        let result = (|| {
            let mut edit = open_edit(&self.data_dir)?;
            edit.book
                .get_mut(id)?
                .toggle_pause(Local::now().naive_local());
            edit.save()?;
            Ok::<_, io::Error>(edit.book)
        })();
        match result {
            Ok(book) => {
                if let Some(view) = self.schedules_view.as_mut() {
                    view.error = None;
                }
                self.update_schedules_view(&book, cx);
            }
            Err(e) => self.schedule_error(e, cx),
        }
    }

    pub(in crate::workspace) fn render_schedules_list(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = &self.schedules_view else {
            return div().into_any_element();
        };
        let now = Local::now();
        div()
            .id("schedules-list")
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .child(
                fv_button("new-schedule", "New schedule", true, true, hx)
                    .w_full()
                    .justify_center()
                    .on_click(cx.listener(|ws, _, window, cx| ws.edit_schedule(None, window, cx))),
            )
            .when(view.book.schedules.is_empty(), |d| {
                d.child(
                    div()
                        .px_2()
                        .py_3()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child("No schedules yet."),
                )
            })
            .children(view.book.schedules.iter().map(|schedule| {
                let id = schedule.id;
                let selected = view.selected == Some(id) && view.draft.is_none();
                let dot_color = if schedule.paused {
                    hx.tx2
                } else if schedule
                    .history
                    .first()
                    .is_some_and(|e| matches!(e.outcome, Outcome::Failed(_)))
                {
                    hx.red
                } else {
                    hx.green
                };
                let time_str = format_clock_12h(schedule.spec.time);
                let cadence_line = if schedule.paused {
                    format!("Paused · {} · {time_str}", schedule.spec.cadence.label())
                } else {
                    format!("{} · {time_str}", schedule.spec.cadence.label())
                };
                let next_line = (!schedule.paused)
                    .then(|| schedule.next_time(now))
                    .flatten()
                    .map(|next| format!("Next {}", format_relative_ampm(next, now, false)));
                div()
                    .id(("schedule-row", id))
                    .role(gpui::Role::Button)
                    .aria_selected(selected)
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .rounded_md()
                    .px_2()
                    .py_1p5()
                    .when(selected, |d| d.bg(selected_row_bg(hx)))
                    .hover(|d| d.bg(hx.surface_hover))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if schedule.paused { hx.tx1 } else { hx.tx0 })
                                    .child(schedule.spec.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(13.0))
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(cadence_line),
                    )
                    .children(next_line.map(|next| {
                        div()
                            .pl(px(13.0))
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(next)
                    }))
                    .on_click(
                        cx.listener(move |ws, _, window, cx| ws.select_schedule(id, window, cx)),
                    )
            }))
            .into_any_element()
    }

    pub(in crate::workspace) fn render_schedules_view(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = &self.schedules_view else {
            return div().into_any_element();
        };
        let selected = view
            .book
            .schedules
            .iter()
            .find(|s| Some(s.id) == view.selected);
        let body = if let Some(draft) = &view.draft {
            self.render_schedule_form(draft, hx, cx)
        } else if let Some(schedule) = selected {
            self.render_schedule_details(view, schedule, hx, cx)
        } else {
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .w_full()
                .max_w(px(520.0))
                .p_5()
                .rounded_lg()
                .border_1()
                .border_color(hx.border)
                .bg(hx.bg1)
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx0)
                        .child("No scheduled factories yet"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(hx.tx2)
                        .child("Create a schedule to run a Factory automatically on a recurring daily, weekday, or weekly cadence."),
                )
                .child(
                    fv_button("empty-new-schedule", "New schedule", true, true, hx).on_click(
                        cx.listener(|ws, _, window, cx| ws.edit_schedule(None, window, cx)),
                    ),
                )
                .into_any_element()
        };
        div()
            .track_focus(&view.focus)
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(hx.bg0)
            .when(!self.prefs.sidebar_open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w(px(210.0))
                        .border_r_1()
                        .border_color(hx.border)
                        .bg(hx.bg1)
                        .child(self.render_schedules_list(hx, cx)),
                )
            })
            .child(
                div()
                    .id("schedule-content")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w_full()
                            .max_w(px(820.0))
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(hx.tx0)
                                    .child("Factory Schedules"),
                            )
                            .child(div().text_xs().text_color(hx.tx2).child(
                                "Schedules use this computer’s local time and run while openOrchestra is open and awake.",
                            )),
                    )
                    .children(view.error.as_ref().map(|e| {
                        div()
                            .w_full()
                            .max_w(px(820.0))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(tint(hx.red, 0.45))
                            .bg(tint(hx.red, 0.10))
                            .text_sm()
                            .text_color(hx.red)
                            .child(e.clone())
                    }))
                    .child(body),
            )
            .into_any_element()
    }

    fn render_schedule_form(
        &self,
        draft: &Draft,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let project = self
            .data
            .repos
            .iter()
            .find(|r| Some(&r.repo_root) == draft.repo.as_ref());
        let choices = match draft.choice {
            Some(Choice::Project) => self
                .data
                .repos
                .iter()
                .map(|repo| {
                    (
                        repo.repo_root.to_string_lossy().into_owned(),
                        format!("{} · {}", repo.name, repo.repo_root.display()),
                    )
                })
                .collect(),
            Some(Choice::Workflow) => self
                .factory
                .workflows
                .iter()
                .map(|w| (w.name.clone(), w.name.clone()))
                .collect(),
            Some(Choice::Cadence) => cadences()
                .into_iter()
                .enumerate()
                .map(|(index, cadence)| (index.to_string(), cadence.label()))
                .collect(),
            None | Some(Choice::Hour | Choice::Minute) => Vec::new(),
        };
        let buttons = [
            (
                Choice::Project,
                "Project",
                project
                    .map_or("Choose project", |p| p.name.as_str())
                    .to_string(),
            ),
            (
                Choice::Workflow,
                "Workflow",
                draft
                    .workflow
                    .clone()
                    .unwrap_or_else(|| "Choose workflow".into()),
            ),
            (Choice::Cadence, "Repeat", draft.cadence.label()),
        ];
        let heading = if draft.id.is_some() {
            "Edit schedule"
        } else {
            "New schedule"
        };
        let brief_body: AnyElement = if draft.preview {
            let empty = draft.brief.read(cx).text(cx).trim().is_empty();
            div()
                .id("schedule-draft-preview")
                .w_full()
                .min_w_0()
                .min_h(px(96.0))
                .max_h(px(260.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(hx.border)
                .bg(hx.bg0)
                .child(if empty {
                    div()
                        .text_sm()
                        .text_color(hx.tx2)
                        .child("Nothing to preview yet.")
                        .into_any_element()
                } else if let Some(doc) = &draft.preview_doc {
                    schedule_markdown(doc, hx, cx).into_any_element()
                } else {
                    div().into_any_element()
                })
                .into_any_element()
        } else {
            task_input("Task brief", &draft.brief, true, None, hx, cx)
                .min_w_0()
                .min_h(px(96.0))
                .max_h(px(260.0))
                .px_2()
                .py_1p5()
                .overflow_hidden()
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(720.0))
            .min_w_0()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(hx.border)
            .bg(hx.bg1)
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(heading),
            )
            .child(labelled_full(
                "Name",
                task_input("Schedule name", &draft.name, false, None, hx, cx)
                    .h(px(30.0))
                    .px_2()
                    .min_w_0()
                    .overflow_hidden(),
                hx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .children(buttons.into_iter().map(|(choice, label, selected)| {
                        labelled_compact(
                            label,
                            fv_button(
                                format!("choose-{label}"),
                                format!("{selected} ▾"),
                                draft.choice == Some(choice),
                                true,
                                hx,
                            )
                            .on_click(cx.listener(
                                move |ws, _, _, cx| {
                                    if let Some(draft) =
                                        ws.schedules_view.as_mut().and_then(|v| v.draft.as_mut())
                                    {
                                        draft.choice =
                                            (draft.choice != Some(choice)).then_some(choice);
                                        cx.notify();
                                    }
                                },
                            )),
                            hx,
                        )
                    })),
            )
            .when_some(
                draft
                    .choice
                    .filter(|c| !matches!(c, Choice::Hour | Choice::Minute)),
                |d, choice| {
                    d.child(
                        div()
                            .id("schedule-option-list")
                            .flex()
                            .flex_col()
                            .gap_1()
                            .w_full()
                            .min_w_0()
                            .max_h(px(220.0))
                            .overflow_y_scroll()
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(hx.border2)
                            .bg(hx.bg0)
                            .children(choices.into_iter().enumerate().map(
                                |(index, (value, label))| {
                                    div()
                                        .id(("schedule-option", index))
                                        .role(gpui::Role::MenuItem)
                                        .flex()
                                        .items_center()
                                        .w_full()
                                        .min_w_0()
                                        .h(px(28.0))
                                        .px_2()
                                        .rounded_md()
                                        .text_sm()
                                        .text_color(hx.tx0)
                                        .cursor_pointer()
                                        .hover(|d| d.bg(hx.surface_hover))
                                        .child(div().flex_1().min_w_0().truncate().child(label))
                                        .on_click(cx.listener(move |ws, _, window, cx| {
                                            ws.pick_schedule_option(choice, &value, window, cx)
                                        }))
                                },
                            )),
                    )
                },
            )
            .children(
                self.factory
                    .workflows
                    .iter()
                    .find(|w| Some(&w.name) == draft.workflow.as_ref())
                    .map(|w| {
                        let permissions = match w.permissions {
                            ::factory::Permissions::Guarded => "Guarded agent permissions",
                            ::factory::Permissions::Unattended => "Unattended agent permissions",
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(hx.tx2).child(permissions))
                            .children(
                                crate::workspace::workflow_edit::permissions_warning(w.permissions)
                                    .map(|warning| {
                                        div().text_xs().text_color(hx.amber).child(warning)
                                    }),
                            )
                    }),
            )
            .child(labelled_full(
                "Checkout base branch",
                task_input("Base branch", &draft.base, false, None, hx, cx)
                    .h(px(30.0))
                    .px_2()
                    .min_w_0()
                    .overflow_hidden(),
                hx,
            ))
            .child(self.render_schedule_clock(draft, hx, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .w_full()
                    .min_w_0()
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
                                    .child("Task brief (Markdown supported)"),
                            )
                            .child(mode_toggle(
                                "schedule-draft-write",
                                "Write",
                                !draft.preview,
                                hx,
                                cx.listener(|ws, _, _, cx| ws.set_draft_preview(false, cx)),
                            ))
                            .child(mode_toggle(
                                "schedule-draft-preview-btn",
                                "Preview",
                                draft.preview,
                                hx,
                                cx.listener(|ws, _, _, cx| ws.set_draft_preview(true, cx)),
                            )),
                    )
                    .child(brief_body),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .child(
                        fv_button("save-schedule", "Save schedule", true, true, hx).on_click(
                            cx.listener(|ws, _, window, cx| ws.persist_schedule(window, cx)),
                        ),
                    )
                    .child(
                        fv_button("cancel-schedule", "Cancel", false, true, hx).on_click(
                            cx.listener(|ws, _, window, cx| ws.cancel_schedule_edit(window, cx)),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_schedule_clock(
        &self,
        draft: &Draft,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (pm, hour) = draft.time.hour12();
        let minute = draft.time.minute();
        let mut clock = div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(div().text_xs().text_color(hx.tx2).child("Local time"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(
                        [
                            (Choice::Hour, "Hours", hour),
                            (Choice::Minute, "Minutes", minute),
                        ]
                        .into_iter()
                        .map(|(choice, label, value)| {
                            fv_button(
                                format!("schedule-clock-{label}"),
                                format!("{value:02} ▾"),
                                draft.choice == Some(choice),
                                true,
                                hx,
                            )
                            .aria_label(format!("{label}, {value:02}"))
                            .aria_expanded(draft.choice == Some(choice))
                            .on_click(cx.listener(
                                move |ws, _, _, cx| {
                                    if let Some(draft) =
                                        ws.schedules_view.as_mut().and_then(|v| v.draft.as_mut())
                                    {
                                        draft.choice =
                                            (draft.choice != Some(choice)).then_some(choice);
                                        cx.notify();
                                    }
                                },
                            ))
                        }),
                    )
                    .children([(false, "AM"), (true, "PM")].into_iter().map(
                        |(period, label)| {
                            fv_button(
                                format!("schedule-clock-{label}"),
                                label,
                                period == pm,
                                true,
                                hx,
                            )
                            .aria_selected(period == pm)
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                if let Some(draft) =
                                    ws.schedules_view.as_mut().and_then(|v| v.draft.as_mut())
                                {
                                    draft.time = with_clock_hour(
                                        draft.time,
                                        draft.time.hour12().1,
                                        period,
                                    );
                                    draft.choice = None;
                                    cx.notify();
                                }
                            }))
                        },
                    ))
                    .child(
                        div()
                            .pl_1()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(format_clock_12h(draft.time)),
                    ),
            );
        if let Some(choice @ (Choice::Hour | Choice::Minute)) = draft.choice {
            let hours = choice == Choice::Hour;
            let (range, selected, label) = if hours {
                (1..=12, hour, "Hours")
            } else {
                (0..=59, minute, "Minutes")
            };
            clock = clock.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2p5()
                    .rounded_md()
                    .border_1()
                    .border_color(hx.border2)
                    .bg(hx.bg0)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().text_color(hx.tx2).child(label))
                            .when(!hours, |d| {
                                d.children([0u32, 15, 30, 45].into_iter().map(|preset| {
                                    fv_button(
                                        format!("schedule-minute-preset-{preset}"),
                                        format!(":{preset:02}"),
                                        minute == preset,
                                        true,
                                        hx,
                                    )
                                    .on_click(cx.listener(
                                        move |ws, _, window, cx| {
                                            ws.pick_schedule_option(
                                                Choice::Minute,
                                                &preset.to_string(),
                                                window,
                                                cx,
                                            )
                                        },
                                    ))
                                }))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .max_w(px(440.0))
                            .children(range.map(|value| {
                                fv_button(
                                    format!("schedule-{label}-{value}"),
                                    format!("{value:02}"),
                                    value == selected,
                                    true,
                                    hx,
                                )
                                .aria_selected(value == selected)
                                .on_click(cx.listener(move |ws, _, window, cx| {
                                    ws.pick_schedule_option(
                                        choice,
                                        &value.to_string(),
                                        window,
                                        cx,
                                    )
                                }))
                            })),
                    ),
            );
        }
        clock.into_any_element()
    }

    fn pick_schedule_option(
        &mut self,
        choice: Choice,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.schedules_view.as_mut().and_then(|v| v.draft.as_mut()) else {
            return;
        };
        match choice {
            Choice::Project => {
                if let Some(repo) = self
                    .data
                    .repos
                    .iter()
                    .find(|r| r.repo_root.to_string_lossy() == value)
                {
                    draft.repo = Some(repo.repo_root.clone());
                    draft
                        .base
                        .update(cx, |e, cx| e.set_text(repo.compare_ref.clone(), window, cx));
                }
            }
            Choice::Workflow => {
                if draft.workflow.as_deref() != Some(value) {
                    draft.legacy_agent = None;
                }
                draft.workflow = Some(value.to_string());
            }
            Choice::Hour => {
                if let Ok(hour) = value.parse() {
                    draft.time = with_clock_hour(draft.time, hour, draft.time.hour12().0);
                }
            }
            Choice::Minute => {
                if let Some(time) = value
                    .parse()
                    .ok()
                    .and_then(|minute| draft.time.with_minute(minute))
                {
                    draft.time = time;
                }
            }
            Choice::Cadence => {
                if let Some(cadence) = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| cadences().get(index).copied())
                {
                    draft.cadence = cadence;
                }
            }
        }
        draft.choice = None;
        cx.notify();
    }

    fn render_schedule_details(
        &self,
        view: &SchedulesView,
        schedule: &Schedule,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = schedule.id;
        let spec = &schedule.spec;
        let now = Local::now();
        let next_run = if schedule.paused {
            "Paused".to_string()
        } else {
            schedule.next_time(now).map_or_else(
                || "Enabled".into(),
                |time| format_relative_ampm(time, now, true),
            )
        };
        let repo_name = spec
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| spec.repo.display().to_string());
        let repo_full = spec.repo.display().to_string();
        let collapsed = view.collapsed_briefs.contains(&id);
        let brief_lines = spec.brief.lines().count().max(1);
        let brief_summary = if brief_lines == 1 {
            "1 line".to_string()
        } else {
            format!("{brief_lines} lines")
        };
        let collapsed_preview = brief_preview_line(&spec.brief);

        let status_pill = if schedule.paused {
            pill("Paused", hx.amber, hx)
        } else {
            pill("Active", hx.green, hx)
        };

        let brief_card = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded_lg()
            .border_1()
            .border_color(hx.border)
            .bg(hx.bg1)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .when(!collapsed, |d| d.border_b_1().border_color(hx.border))
                    .child(
                        div()
                            .id("schedule-brief-collapse")
                            .role(gpui::Role::Button)
                            .aria_expanded(!collapsed)
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                if let Some(view) = ws.schedules_view.as_mut() {
                                    if !view.collapsed_briefs.remove(&id) {
                                        view.collapsed_briefs.insert(id);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(hx.tx2)
                                    .child(if collapsed { "▸" } else { "▾" }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(hx.tx0)
                                    .child("Task brief"),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(hx.tx2)
                                    .child(format!("· {brief_summary}")),
                            )
                            .when(collapsed && !collapsed_preview.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .pl_1()
                                        .text_xs()
                                        .text_color(hx.tx2)
                                        .child(collapsed_preview),
                                )
                            }),
                    )
                    .when(!collapsed, |d| {
                        d.child(mode_toggle(
                            "schedule-brief-md",
                            "Markdown",
                            view.brief_markdown,
                            hx,
                            cx.listener(|ws, _, _, cx| {
                                if let Some(view) = ws.schedules_view.as_mut() {
                                    view.brief_markdown = true;
                                    cx.notify();
                                }
                            }),
                        ))
                        .child(mode_toggle(
                            "schedule-brief-plain",
                            "Plain",
                            !view.brief_markdown,
                            hx,
                            cx.listener(|ws, _, _, cx| {
                                if let Some(view) = ws.schedules_view.as_mut() {
                                    view.brief_markdown = false;
                                    cx.notify();
                                }
                            }),
                        ))
                    })
                    .child(copy_button(
                        "schedule-brief-copy",
                        spec.brief.clone(),
                        hx,
                        cx,
                    )),
            )
            .when(!collapsed, |d| {
                let content: AnyElement = if view.brief_markdown {
                    match &view.brief_doc {
                        Some(doc) => schedule_markdown(doc, hx, cx).into_any_element(),
                        None => plain_brief(&spec.brief, hx),
                    }
                } else {
                    plain_brief(&spec.brief, hx)
                };
                d.child(
                    div()
                        .id("schedule-brief-body")
                        .w_full()
                        .min_w_0()
                        .max_h(px(360.0))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .px_3()
                        .py_2p5()
                        .child(content),
                )
            });

        let history_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(hx.tx0)
                            .child("History"),
                    )
                    .when(!schedule.history.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child(format!("{}", schedule.history.len())),
                        )
                    }),
            )
            .child(if schedule.history.is_empty() {
                div()
                    .w_full()
                    .px_3()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(hx.border)
                    .bg(hx.bg1)
                    .text_sm()
                    .text_color(hx.tx2)
                    .child("No occurrences yet. Click Run now to trigger a run immediately.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .rounded_lg()
                    .border_1()
                    .border_color(hx.border)
                    .bg(hx.bg1)
                    .overflow_hidden()
                    .children(schedule.history.iter().enumerate().map(|(idx, entry)| {
                        let time = DateTime::from_timestamp(entry.at, 0)
                            .map(|time| format_relative_ampm(time.with_timezone(&Local), now, false))
                            .unwrap_or_default();
                        let source = if entry.manual { "Run now" } else { "Scheduled" };
                        let (dot_color, status, status_color) = match &entry.outcome {
                            Outcome::Starting => (hx.accent, "Starting…".into(), hx.tx1),
                            Outcome::Started(_) => (hx.green, "Factory run created".into(), hx.tx2),
                            Outcome::Skipped => (
                                hx.amber,
                                "Skipped because the previous run is still active".into(),
                                hx.amber,
                            ),
                            Outcome::Failed(error) => (hx.red, error.clone(), hx.red),
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .w_full()
                            .min_w_0()
                            .when(idx > 0, |d| d.border_t_1().border_color(hx.border))
                            .px_3()
                            .py_2p5()
                            .text_sm()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.0))
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(hx.tx0)
                                                    .child(time),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(hx.surface)
                                                    .border_1()
                                                    .border_color(hx.border)
                                                    .text_xs()
                                                    .text_color(hx.tx2)
                                                    .child(source),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(status_color)
                                            .child(status),
                                    ),
                            )
                            .when_some(
                                match &entry.outcome {
                                    Outcome::Started(run) => Some(run.clone()),
                                    _ => None,
                                },
                                |d, run| {
                                    d.child(
                                        fv_button(
                                            format!("schedule-open-run-{}", entry.number),
                                            "Open run",
                                            false,
                                            true,
                                            hx,
                                        )
                                        .flex_none()
                                        .on_click(cx.listener(
                                            move |ws, _, window, cx| {
                                                if !ws
                                                    .task_store
                                                    .tasks()
                                                    .iter()
                                                    .any(|task| task.slug == run.task_slug)
                                                {
                                                    if let Err(error) = ws.reload_scheduled_tasks() {
                                                        ws.schedule_error(error, cx);
                                                        return;
                                                    }
                                                    if !ws
                                                        .task_store
                                                        .tasks()
                                                        .iter()
                                                        .any(|task| task.slug == run.task_slug)
                                                    {
                                                        ws.schedule_error(
                                                            "The task for this run was removed.",
                                                            cx,
                                                        );
                                                        return;
                                                    }
                                                    ws.refresh(window, cx);
                                                }
                                                ws.open_factory_view(
                                                    Some(&run.run_id),
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    )
                                },
                            )
                    }))
                    .into_any_element()
            });

        div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(820.0))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(hx.tx0)
                                    .child(spec.name.clone()),
                            )
                            .child(status_pill),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .child(
                                fv_button("schedule-run-now", "Run now", true, true, hx).on_click(
                                    cx.listener(move |ws, _, window, cx| {
                                        if let Some(view) = ws.schedules_view.as_mut() {
                                            view.error = None;
                                        }
                                        if let Err(e) =
                                            ws.dispatch_factory_schedules(Some(id), window, cx)
                                        {
                                            ws.schedule_error(e, cx);
                                        }
                                    }),
                                ),
                            )
                            .child(
                                fv_button(
                                    "schedule-pause",
                                    if schedule.paused { "Resume" } else { "Pause" },
                                    false,
                                    true,
                                    hx,
                                )
                                .on_click(
                                    cx.listener(move |ws, _, _, cx| ws.pause_schedule(id, cx)),
                                ),
                            )
                            .child(
                                fv_button("schedule-edit", "Edit", false, true, hx).on_click(
                                    cx.listener(move |ws, _, window, cx| {
                                        ws.edit_schedule(Some(id), window, cx)
                                    }),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_5()
                    .gap_y_2()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(hx.border)
                    .bg(hx.bg1)
                    .child(meta_item(
                        "Schedule",
                        format!("{} at {}", spec.cadence.label(), format_clock_12h(spec.time)),
                        None,
                        false,
                        hx,
                    ))
                    .child(meta_item("Next run", next_run, None, false, hx))
                    .child(meta_item("Project", repo_name, Some(repo_full), false, hx))
                    .child(meta_item("Base branch", spec.base_ref.clone(), None, true, hx))
                    .child(meta_item("Workflow", spec.workflow.clone(), None, false, hx)),
            )
            .child(brief_card)
            .child(history_section)
            .into_any_element()
    }
}

fn schedule_markdown(
    markdown: &Entity<markdown::Markdown>,
    hx: &HarnessTheme,
    cx: &App,
) -> markdown::MarkdownElement {
    let mut style = record_markdown_style(hx, cx);
    style.base_text_style.font_size = px(BRIEF_TEXT_PX).into();
    style.base_text_style.color = hx.tx0.into();
    markdown::MarkdownElement::new(markdown.clone(), style).on_url_click(|url, _, cx| {
        if link_opens(&url) {
            cx.open_url(&url);
        }
    })
}

fn plain_brief(text: &str, hx: &HarnessTheme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .font_family(hx.font_mono)
        .text_xs()
        .text_color(hx.tx1)
        .children(text.lines().map(|line| {
            div()
                .w_full()
                .min_w_0()
                .min_h(px(16.0))
                .child(if line.is_empty() {
                    " ".to_string()
                } else {
                    line.to_string()
                })
        }))
        .into_any_element()
}

fn mode_toggle(
    id: &'static str,
    label: &'static str,
    active: bool,
    hx: &HarnessTheme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_selected(active)
        .flex_none()
        .px_2()
        .py(px(2.0))
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .border_1()
        .when(active, |d| {
            d.bg(tint(hx.accent, 0.16))
                .border_color(tint(hx.accent, 0.45))
                .text_color(hx.accent)
        })
        .when(!active, |d| {
            d.bg(hx.bg0)
                .border_color(hx.border)
                .text_color(hx.tx2)
                .hover(|d| d.text_color(hx.tx0).bg(hx.surface_hover))
        })
        .on_click(on_click)
        .child(label)
}

fn pill(label: &'static str, color: gpui::Rgba, hx: &HarnessTheme) -> gpui::Div {
    let _ = hx;
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(tint(color, 0.14))
        .border_1()
        .border_color(tint(color, 0.35))
        .text_xs()
        .text_color(color)
        .child(div().size(px(6.0)).rounded_full().bg(color))
        .child(label)
}

fn meta_item(
    label: &'static str,
    value: String,
    tooltip: Option<String>,
    mono: bool,
    hx: &HarnessTheme,
) -> gpui::Stateful<gpui::Div> {
    let base = div()
        .id(gpui::SharedString::from(format!("schedule-meta-{label}")))
        .flex()
        .flex_col()
        .gap_0p5()
        .min_w_0()
        .max_w(px(240.0))
        .child(div().text_xs().text_color(hx.tx2).child(label))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(hx.tx0)
                .when(mono, |d| d.font_family(hx.font_mono).text_xs())
                .child(value),
        );
    match tooltip {
        Some(text) => base.tooltip(tip(text)),
        None => base,
    }
}

fn open_edit(root: &std::path::Path) -> io::Result<ScheduleEdit> {
    ScheduleEdit::try_open(root)?.ok_or_else(|| {
        io::Error::other("Another openOrchestra window is updating schedules. Try again shortly.")
    })
}

fn field(
    text: &str,
    placeholder: &'static str,
    multiline: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = if multiline {
            Editor::auto_height(4, 10, window, cx)
        } else {
            Editor::single_line(window, cx)
        };
        editor.set_placeholder_text(placeholder, window, cx);
        if !text.is_empty() {
            editor.set_text(text, window, cx);
        }
        editor
    })
}

/// Full-width labelled text input container so editors wrap inside the form
/// instead of shrinking or overflowing horizontally.
fn labelled_full(label: &'static str, field: impl IntoElement, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(div().text_xs().text_color(hx.tx2).child(label))
        .child(field)
}

/// Compact labelled control container for buttons that size to their label.
fn labelled_compact(label: &'static str, field: impl IntoElement, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_1()
        .child(div().text_xs().text_color(hx.tx2).child(label))
        .child(field)
}

fn cadences() -> [Cadence; 9] {
    use Weekday::*;
    [
        Cadence::Daily,
        Cadence::Weekdays,
        Cadence::Weekly(Mon),
        Cadence::Weekly(Tue),
        Cadence::Weekly(Wed),
        Cadence::Weekly(Thu),
        Cadence::Weekly(Fri),
        Cadence::Weekly(Sat),
        Cadence::Weekly(Sun),
    ]
}

fn with_clock_hour(time: NaiveTime, hour: u32, pm: bool) -> NaiveTime {
    if (1..=12).contains(&hour) {
        time.with_hour(hour % 12 + if pm { 12 } else { 0 })
            .unwrap_or(time)
    } else {
        time
    }
}

fn format_clock_12h(time: NaiveTime) -> String {
    time.format("%-I:%M %p").to_string()
}

/// Human-friendly 12-hour AM/PM timestamp relative to `now`:
/// `Today, 2:30 PM`, `Tomorrow, 9:00 AM`, `Yesterday, 4:15 PM`,
/// `Thu, Dec 10 · 9:00 AM`, or `Dec 10, 2025 · 9:00 AM`.
fn format_relative_ampm(
    at: DateTime<Local>,
    now: DateTime<Local>,
    with_tz: bool,
) -> String {
    let day_diff = (at.date_naive() - now.date_naive()).num_days();
    let clock = if with_tz {
        at.format("%-I:%M %p %Z").to_string()
    } else {
        at.format("%-I:%M %p").to_string()
    };
    match day_diff {
        0 => format!("Today, {clock}"),
        1 => format!("Tomorrow, {clock}"),
        -1 => format!("Yesterday, {clock}"),
        _ if at.year() == now.year() => format!("{} · {clock}", at.format("%a, %b %-d")),
        _ => format!("{} · {clock}", at.format("%b %-d, %Y")),
    }
}

/// First non-empty line of a Markdown/plain brief, stripped of leading Markdown
/// heading/bullet markers for the collapsed card preview.
fn brief_preview_line(brief: &str) -> String {
    brief
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| {
            line.trim_start_matches(['#', '-', '*', '>'])
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    #[test]
    fn clock_handles_noon_and_midnight_without_changing_the_minute() {
        let time = NaiveTime::from_hms_opt(9, 37, 0).unwrap();
        assert_eq!(
            with_clock_hour(time, 12, false).format("%H:%M").to_string(),
            "00:37"
        );
        assert_eq!(
            with_clock_hour(time, 12, true).format("%H:%M").to_string(),
            "12:37"
        );
        assert_eq!(
            with_clock_hour(time, 9, true).format("%H:%M").to_string(),
            "21:37"
        );
        assert_eq!(format_clock_12h(with_clock_hour(time, 9, true)), "9:37 PM");
        assert_eq!(format_clock_12h(with_clock_hour(time, 12, false)), "12:37 AM");
    }

    #[test]
    fn relative_ampm_labels_today_tomorrow_yesterday_and_other_dates() {
        let local = |y, m, d, h, min| {
            let dt = NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(h, min, 0)
                .unwrap();
            Local.from_local_datetime(&dt).earliest().unwrap()
        };
        let now = local(2026, 12, 9, 10, 0);
        assert_eq!(
            format_relative_ampm(local(2026, 12, 9, 14, 30), now, false),
            "Today, 2:30 PM"
        );
        assert_eq!(
            format_relative_ampm(local(2026, 12, 10, 9, 0), now, false),
            "Tomorrow, 9:00 AM"
        );
        assert_eq!(
            format_relative_ampm(local(2026, 12, 8, 16, 15), now, false),
            "Yesterday, 4:15 PM"
        );
        assert_eq!(
            format_relative_ampm(local(2026, 12, 14, 8, 5), now, false),
            "Mon, Dec 14 · 8:05 AM"
        );
        assert_eq!(
            format_relative_ampm(local(2025, 11, 3, 21, 0), now, false),
            "Nov 3, 2025 · 9:00 PM"
        );
    }

    #[test]
    fn brief_preview_line_strips_markdown_prefix_and_blank_lines() {
        assert_eq!(
            brief_preview_line("\n\n  ## Nightly dependency audit  \n- Check crates"),
            "Nightly dependency audit"
        );
        assert_eq!(brief_preview_line("   \n\t\n"), "");
    }
}
