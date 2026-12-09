use std::{io, path::PathBuf};

use chrono::{DateTime, Local, NaiveTime, Timelike, Weekday};
use editor::Editor;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};

use super::{factory_view::fv_button, new_task::task_input};
use crate::theme::HarnessTheme;
use crate::workspace::{
    HarnessWorkspace,
    factory_schedules::{Cadence, Outcome, Schedule, ScheduleBook, ScheduleEdit, ScheduleSpec},
};
use worktrees::AgentKind;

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
}

pub(in crate::workspace) struct SchedulesView {
    focus: FocusHandle,
    book: ScheduleBook,
    selected: Option<u64>,
    draft: Option<Draft>,
    error: Option<String>,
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
            self.schedules_view = Some(SchedulesView {
                focus,
                selected: book.schedules.first().map(|s| s.id),
                book,
                draft: None,
                error,
            });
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
            cx.notify();
        }
    }

    fn schedule_error(&mut self, error: impl std::fmt::Display, cx: &mut Context<Self>) {
        if let Some(view) = self.schedules_view.as_mut() {
            view.error = Some(error.to_string());
            cx.notify();
        }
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
            name: field(spec.map_or("", |s| &s.name), false, window, cx),
            base: field(
                spec.map_or_else(
                    || repo.map_or("", |r| r.compare_ref.as_str()),
                    |s| &s.base_ref,
                ),
                false,
                window,
                cx,
            ),
            time: spec.map_or(NaiveTime::from_hms_opt(9, 0, 0).unwrap(), |s| s.time),
            brief: field(spec.map_or("", |s| &s.brief), true, window, cx),
            repo: spec
                .map(|s| s.repo.clone())
                .or_else(|| repo.map(|r| r.repo_root.clone())),
            workflow: spec
                .map(|s| s.workflow.clone())
                .or_else(|| self.factory.workflows.first().map(|w| w.name.clone())),
            legacy_agent: spec.and_then(|s| s.legacy_agent.clone()),
            cadence: spec.map_or_else(Cadence::default, |s| s.cadence),
            choice: None,
        };
        window.focus(&draft.name.focus_handle(cx), cx);
        view.draft = Some(draft);
        view.error = None;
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
                self.update_schedules_view(&book, cx);
                if let Some(view) = self.schedules_view.as_mut() {
                    view.selected = Some(id);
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
                    .on_click(cx.listener(|ws, _, window, cx| ws.edit_schedule(None, window, cx))),
            )
            .children(view.book.schedules.iter().map(|schedule| {
                let id = schedule.id;
                div()
                    .id(("schedule-row", id))
                    .role(gpui::Role::Button)
                    .aria_selected(view.selected == Some(id))
                    .cursor_pointer()
                    .rounded_md()
                    .p_2()
                    .text_sm()
                    .text_color(hx.tx0)
                    .when(view.selected == Some(id) && view.draft.is_none(), |d| {
                        d.bg(hx.surface)
                    })
                    .hover(|d| d.bg(hx.surface_hover))
                    .child(schedule.spec.name.clone())
                    .child(
                        div()
                            .text_xs()
                            .text_color(hx.tx2)
                            .child(if schedule.paused {
                                "Paused".into()
                            } else {
                                schedule.spec.cadence.label()
                            }),
                    )
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.cancel_schedule_edit(window, cx);
                        if let Some(view) = ws.schedules_view.as_mut() {
                            view.selected = Some(id);
                        }
                        cx.notify();
                    }))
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
            self.render_schedule_details(schedule, hx, cx)
        } else {
            div()
                .text_color(hx.tx1)
                .child("Create a schedule to run a Factory on a recurring basis.")
                .into_any_element()
        };
        div().track_focus(&view.focus).flex().flex_1().min_w_0().min_h_0().bg(hx.bg0)
            .when(!self.prefs.sidebar_open, |d| d.child(div().flex().flex_col().w(px(186.0)).border_r_1().border_color(hx.border)
                .child(self.render_schedules_list(hx, cx))))
            .child(div().id("schedule-content").flex().flex_col().flex_1().min_w_0().min_h_0().overflow_y_scroll().p_5().gap_3()
                .child(div().text_lg().text_color(hx.tx0).child("Factory Schedules"))
                .child(div().text_sm().text_color(hx.tx2).child("Schedules use this computer’s local time and run while openOrchestra is open and the computer is awake."))
                .children(view.error.as_ref().map(|e| div().text_sm().text_color(hx.red).child(e.clone())))
                .child(body))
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
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .max_w(px(650.0))
            .child(labelled(
                "Name",
                task_input("Schedule name", &draft.name, false, None, hx, cx),
                hx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .children(buttons.into_iter().map(|(choice, label, selected)| {
                        labelled(
                            label,
                            fv_button(
                                format!("choose-{label}"),
                                selected,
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
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_1()
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(hx.border)
                            .bg(hx.surface)
                            .children(choices.into_iter().enumerate().map(
                                |(index, (value, label))| {
                                    fv_button(
                                        format!("schedule-option-{index}"),
                                        label,
                                        false,
                                        true,
                                        hx,
                                    )
                                    .on_click(cx.listener(
                                        move |ws, _, window, cx| {
                                            ws.pick_schedule_option(choice, &value, window, cx)
                                        },
                                    ))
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
            .child(labelled(
                "Checkout base branch",
                task_input("Base branch", &draft.base, false, None, hx, cx),
                hx,
            ))
            .child(self.render_schedule_clock(draft, hx, cx))
            .child(labelled(
                "Task brief",
                task_input("Task brief", &draft.brief, true, None, hx, cx),
                hx,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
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
            .child(div().text_xs().text_color(hx.tx2).child("Local time"))
            .child(
                div()
                    .flex()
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
                    .children(
                        [(false, "AM"), (true, "PM")]
                            .into_iter()
                            .map(|(period, label)| {
                                fv_button(
                                    format!("schedule-clock-{label}"),
                                    label,
                                    period == pm,
                                    true,
                                    hx,
                                )
                                .aria_selected(period == pm)
                                .on_click(cx.listener(
                                    move |ws, _, _, cx| {
                                        if let Some(draft) = ws
                                            .schedules_view
                                            .as_mut()
                                            .and_then(|v| v.draft.as_mut())
                                        {
                                            draft.time = with_clock_hour(
                                                draft.time,
                                                draft.time.hour12().1,
                                                period,
                                            );
                                            draft.choice = None;
                                            cx.notify();
                                        }
                                    },
                                ))
                            }),
                    ),
            );
        if let Some(choice @ (Choice::Hour | Choice::Minute)) = draft.choice {
            let hours = choice == Choice::Hour;
            let (range, selected, label) = if hours {
                (1..=12, hour, "Hours")
            } else {
                (0..=59, minute, "Minutes")
            };
            clock =
                clock.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(hx.border)
                        .bg(hx.surface)
                        .child(div().text_xs().text_color(hx.tx2).child(label))
                        .child(div().flex().flex_wrap().gap_1().max_w(px(410.0)).children(
                            range.map(|value| {
                                fv_button(
                                    format!("schedule-{label}-{value}"),
                                    format!("{value:02}"),
                                    value == selected,
                                    true,
                                    hx,
                                )
                                .aria_selected(value == selected)
                                .on_click(cx.listener(
                                    move |ws, _, window, cx| {
                                        ws.pick_schedule_option(
                                            choice,
                                            &value.to_string(),
                                            window,
                                            cx,
                                        )
                                    },
                                ))
                            }),
                        )),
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
        schedule: &Schedule,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = schedule.id;
        let spec = &schedule.spec;
        let status = if schedule.paused {
            "Paused".into()
        } else {
            schedule.next_time(Local::now()).map_or_else(
                || "Enabled".into(),
                |time| format!("Next run {}", time.format("%a, %b %d at %-I:%M %p %Z")),
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .max_w(px(800.0))
            .child(div().text_lg().text_color(hx.tx0).child(spec.name.clone()))
            .child(div().text_sm().text_color(hx.tx1).child(format!(
                "{} at {} · {status}",
                spec.cadence.label(),
                spec.time.format("%-I:%M %p")
            )))
            .child(div().text_sm().text_color(hx.tx2).child(format!(
                "{} · {} · {}",
                spec.repo.display(),
                spec.base_ref,
                spec.workflow
            )))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        fv_button("schedule-run-now", "Run now", true, true, hx).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                if let Some(view) = ws.schedules_view.as_mut() {
                                    view.error = None;
                                }
                                if let Err(e) = ws.dispatch_factory_schedules(Some(id), window, cx)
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
                        .on_click(cx.listener(move |ws, _, _, cx| ws.pause_schedule(id, cx))),
                    )
                    .child(
                        fv_button("schedule-edit", "Edit", false, true, hx).on_click(cx.listener(
                            move |ws, _, window, cx| ws.edit_schedule(Some(id), window, cx),
                        )),
                    ),
            )
            .child(div().text_sm().text_color(hx.tx1).child(spec.brief.clone()))
            .child(div().pt_2().text_color(hx.tx0).child("History"))
            .when(schedule.history.is_empty(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(hx.tx2)
                        .child("No occurrences yet."),
                )
            })
            .children(schedule.history.iter().map(|entry| {
                let time = DateTime::from_timestamp(entry.at, 0)
                    .map(|time| {
                        time.with_timezone(&Local)
                            .format("%b %d, %Y %-I:%M %p")
                            .to_string()
                    })
                    .unwrap_or_default();
                let source = if entry.manual { "Run now" } else { "Scheduled" };
                let status = match &entry.outcome {
                    Outcome::Starting => "Starting".into(),
                    Outcome::Started(_) => "Factory run created".into(),
                    Outcome::Skipped => "Skipped because the previous run is active".into(),
                    Outcome::Failed(error) => error.clone(),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(hx.border)
                    .py_2()
                    .text_sm()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_1()
                            .child(div().text_color(hx.tx1).child(format!("{time} · {source}")))
                            .child(
                                div()
                                    .text_color(if matches!(entry.outcome, Outcome::Failed(_)) {
                                        hx.red
                                    } else {
                                        hx.tx2
                                    })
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
                                        ws.open_factory_view(Some(&run.run_id), false, window, cx);
                                    },
                                )),
                            )
                        },
                    )
            }))
            .into_any_element()
    }
}

fn open_edit(root: &std::path::Path) -> io::Result<ScheduleEdit> {
    ScheduleEdit::try_open(root)?.ok_or_else(|| {
        io::Error::other("Another openOrchestra window is updating schedules. Try again shortly.")
    })
}

fn field(text: &str, multiline: bool, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = if multiline {
            Editor::auto_height(3, 8, window, cx)
        } else {
            Editor::single_line(window, cx)
        };
        editor.set_text(text, window, cx);
        editor
    })
}

fn labelled(label: &'static str, field: impl IntoElement, hx: &HarnessTheme) -> gpui::Div {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
