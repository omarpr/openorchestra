//! Centered "New task" dialog — name, brief, optional branch, project members —
//! and its single-project "New worktree" mode, opened from a PROJECTS row.

use super::super::*;
use super::{modal_button, modal_control, toggled};
use gpui::SharedString;
use crate::workspace::factory::{NewTaskPrimary, NewTaskStep, new_task_primary, shown_new_task_step};
use crate::workspace::linear::{Picked, TicketBody, ticket_body};

impl HarnessWorkspace {
    /// Push `feat/{slug}` into the branch field placeholder when the name changes.
    pub(crate) fn sync_new_task_branch_placeholder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let auto = self.new_task.as_ref().map(|dialog| {
            let name = dialog.name.read(cx).text(cx);
            format!("feat/{}", task_name_slug(name.trim()))
        });
        let Some(auto) = auto else { return };
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        if dialog.auto_branch_shown == auto {
            return;
        }
        dialog.branch.update(cx, |e, cx| {
            e.set_placeholder_text(auto.as_str(), window, cx);
        });
        dialog.auto_branch_shown = auto;
    }

    /// Files dropped (or pasted from Finder) onto the Brief: the images it
    /// takes join its row; the rest get a note.
    pub(crate) fn add_brief_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        dialog.brief_image_notes.clear();
        for path in paths {
            let added = dialog.brief_images.iter().any(|image| {
                matches!(&image.attachment, worktrees::Attachment::File(p) if p == path)
            });
            if added {
                continue;
            }
            let size = std::fs::metadata(path)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len());
            let accepted = match size {
                Some(size) => accept_image(path, size),
                None => Err(format!(
                    "‘{}’ is not an image (PNG, JPEG, GIF or WebP)",
                    shown_name(path)
                )),
            };
            if let Err(note) = accepted {
                dialog.brief_image_notes.push(note);
                continue;
            }
            if let Err(note) = accept_image_count(dialog.brief_images.len()) {
                dialog.brief_image_notes.push(note);
                break;
            }
            dialog.brief_images.push(BriefImage {
                attachment: worktrees::Attachment::File(path.clone()),
                thumb: gpui::ImageSource::from(path.clone()),
            });
        }
        cx.notify();
    }

    /// Paste into the Brief: an image on the clipboard (or image files
    /// copied in Finder) joins its row and `true` is returned; anything else
    /// is left to the editor's own text paste.
    pub(crate) fn paste_into_brief(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let image = match brief_paste(item.entries()) {
            BriefPaste::Text => return false,
            BriefPaste::Files(paths) => {
                self.add_brief_files(&paths, cx);
                return true;
            }
            BriefPaste::Image(image) => image,
        };
        let Some(dialog) = self.new_task.as_mut() else {
            return false;
        };
        dialog.brief_image_notes.clear();
        let n = dialog.pasted_images + 1;
        let accepted = match pasted_image(image.format, &image.bytes) {
            Some((format, bytes)) => {
                let name = match format {
                    gpui::ImageFormat::Png => pasted_name(n),
                    format => format!("pasted-{n}.{}", format.extension()),
                };
                accept_image(Path::new(&name), bytes.len() as u64)
                    .and_then(|()| accept_image_count(dialog.brief_images.len()))
                    .map(|()| (name, format, bytes))
            }
            None => {
                let name = format!("pasted-{n}.{}", image.format.extension());
                Err(format!("‘{name}’ is not an image (PNG, JPEG, GIF or WebP)"))
            }
        };
        match accepted {
            Ok((name, format, bytes)) => {
                dialog.pasted_images = n;
                let thumb = Arc::new(gpui::Image::from_bytes(format, bytes.clone()));
                dialog.brief_images.push(BriefImage {
                    attachment: worktrees::Attachment::Bytes { name, data: bytes },
                    thumb: gpui::ImageSource::from(thumb),
                });
            }
            Err(note) => dialog.brief_image_notes.push(note),
        }
        cx.notify();
        true
    }

    /// The Brief's ✕ on its `index`th image.
    fn remove_brief_image(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(dialog) = self.new_task.as_mut()
            && index < dialog.brief_images.len()
        {
            dialog.brief_images.remove(index);
            dialog.brief_image_notes.clear();
            cx.notify();
        }
    }

    /// The Brief's images, about 64 px each, a ✕ on each to remove it.
    fn render_brief_images(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let images = self
            .new_task
            .as_ref()
            .map(|dialog| dialog.brief_images.as_slice())
            .unwrap_or_default();
        div()
            .id("new-task-brief-images")
            .flex()
            .flex_wrap()
            .gap_2()
            .children(images.iter().enumerate().map(|(i, image)| {
                let name = image.attachment.name();
                div()
                    .id(("new-task-brief-image", i))
                    .relative()
                    .size(px(64.0))
                    .flex_shrink_0()
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(hx.border2)
                    .bg(hx.bg0)
                    .role(gpui::Role::Image)
                    .aria_label(name.clone())
                    .child(
                        gpui::img(image.thumb.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .child(
                        modal_button(("new-task-brief-image-remove", i), format!("Remove {name}"), hx)
                            .absolute()
                            .top(px(2.0))
                            .right(px(2.0))
                            .size(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(hx.surface2)
                            .text_xs()
                            .text_color(hx.tx1)
                            .cursor_pointer()
                            .hover(|d| d.text_color(hx.tx0))
                            .child("✕")
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.remove_brief_image(i, cx);
                            })),
                    )
            }))
    }

    /// Full-window overlay with the new-task form. Click outside or Escape cancels.
    pub(crate) fn render_new_task_dialog(
        &self,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(dialog) = self.new_task.as_ref() else {
            return div().into_any_element();
        };

        // Worktree mode: opened from a PROJECTS row, for that project only.
        let worktree_for = dialog.worktree_for.clone();
        let is_worktree = worktree_for.is_some();
        let title = if is_worktree {
            "New worktree"
        } else {
            "New task"
        };
        let name_error: Option<SharedString> = dialog
            .name_required
            .then_some(SharedString::from("Enter a name."))
            .or_else(|| dialog.name_refusal.clone().map(SharedString::from));
        let factory_offered = self.new_task_factory_offered();
        let factory_on = dialog.factory;
        let brief_error = (factory_offered && dialog.factory_brief_required)
            .then_some("A factory run needs a request in the brief.");
        let factory_refusal = dialog
            .factory_refusal
            .clone()
            .filter(|_| factory_offered && factory_on);
        let factory = factory_offered && factory_on;
        let accent = hx.accent;
        let has_brief_images = !dialog.brief_images.is_empty();
        let brief_image_notes = dialog.brief_image_notes.clone();
        let step = shown_new_task_step(dialog.step, factory);
        let primary = new_task_primary(dialog.step, factory);

        // The Projects list's width: the card's, inside its padding and border.
        let card_w = px(DIALOG_W).min(window.viewport_size().width - px(24.0));
        let list_w = card_w - px(42.0);

        let card = dialog.focus.card(div().id("new-task-card"), title);
        let card =
            card.w(card_w)
                // As tall as the window allows: a fixed cap squeezed the
                // project list to one row once the factory stages were added.
                .max_h(window.viewport_size().height - px(48.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_4()
                .p_5()
                .rounded_lg()
                .bg(hx.surface2)
                .border_1()
                .border_color(hx.border2)
                .shadow_lg()
                .on_action(cx.listener(Self::confirm_edit))
                .on_action(cx.listener(Self::cancel_edit))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                )
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(title),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(self.render_new_task_info(hx, is_worktree))
                                .child(
                                    modal_button("new-task-close", "Close", hx)
                                        .px_2()
                                        .rounded_md()
                                        .text_sm()
                                        .text_color(hx.tx2)
                                        .cursor_pointer()
                                        .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
                                        .child("✕")
                                        .on_click(cx.listener(|ws, _, window, cx| {
                                            ws.close_new_task(window, cx);
                                        })),
                                ),
                        ),
                );
        let card = if step == NewTaskStep::Workflow {
            card.child(self.render_new_task_summary(hx, cx))
                .child(self.render_new_task_workflows(list_w, hx, cx))
                .child(self.render_new_task_approvals(hx, cx))
                .when_some(factory_refusal, |d, refusal| d.child(refusal_note(refusal, hx)))
        } else {
            card
                    // The ticket first: picking one names the task and fills
                    // the brief. A project's plain worktree has neither.
                    .when(!is_worktree, |d| d.children(self.render_new_task_ticket(hx, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("Name", hx))
                            .child(dialog_input(task_input(
                                "Name",
                                &dialog.name,
                                false,
                                name_error.as_deref(),
                                hx,
                                cx,
                            )))
                            .when_some(name_error, |d, error| {
                                d.child(
                                    div()
                                        .id("new-task-name-error")
                                        .role(gpui::Role::Alert)
                                        .aria_label(error.clone())
                                        .text_xs()
                                        .text_color(hx.red)
                                        .child(error),
                                )
                            }),
                    )
                    // The brief and its images are a task's: a project's plain
                    // worktree takes a name and branch only.
                    .when(!is_worktree, |d| d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            // A factory run needs its request in the brief.
                            .child(field_label_info(
                                "Brief",
                                "new-task-brief-info",
                                "Shared with every agent as the starting prompt. Drop or paste images to add them.",
                                hx,
                            ))
                            .child(
                                dialog_box(task_input("Brief", &dialog.brief, true, brief_error, hx, cx))
                                    // Images dropped or pasted here join the brief.
                                    .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                                        style.border_color(accent)
                                    })
                                    .on_drop(cx.listener(|ws, paths: &gpui::ExternalPaths, _, cx| {
                                        ws.add_brief_files(paths.paths(), cx);
                                    }))
                                    .capture_action(cx.listener(
                                        |ws, _: &editor::actions::Paste, _, cx| {
                                            if ws.paste_into_brief(cx) {
                                                cx.stop_propagation();
                                            }
                                        },
                                    )),
                            )
                            .when(has_brief_images, |d| d.child(self.render_brief_images(hx, cx)))
                            .children(brief_image_notes.into_iter().enumerate().map(|(i, note)| {
                                div()
                                    .id(("new-task-brief-image-note", i))
                                    .role(gpui::Role::Alert)
                                    .aria_label(note.clone())
                                    .text_xs()
                                    .text_color(hx.red)
                                    .child(note)
                            }))
                            .when_some(brief_error, |d, error| {
                                d.child(
                                    div()
                                        .id("new-task-brief-error")
                                        .role(gpui::Role::Alert)
                                        .aria_label(error)
                                        .text_xs()
                                        .text_color(hx.red)
                                        .child(error),
                                )
                            }),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label_info(
                                "Branch",
                                "new-task-branch-info",
                                if is_worktree {
                                    "Leave it empty to use the name shown in the box, made from the worktree's name."
                                } else {
                                    "Leave it empty to use the name shown in the box, made from the task's name."
                                },
                                hx,
                            ))
                            .child(dialog_input(task_input("Branch", &dialog.branch, false, None, hx, cx))),
                    )
                    .when(factory_offered, |d| {
                        d.child(render_factory_checkbox(factory_on, hx, cx))
                    })
                    .when_some(factory_refusal.clone(), |d, refusal| {
                        // Under "Run as factory": px_1 + the 16px box + gap_2.
                        d.child(refusal_note(refusal, hx).pl(px(28.0)))
                    })
                    .child(match &worktree_for {
                        // One project, fixed by where `+` was clicked: shown, not picked.
                        Some(repo) => div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("Project", hx))
                            .child(
                                div()
                                    .text_sm()
                                    .font_family(hx.font_mono)
                                    .text_color(hx.tx1)
                                    .child(repo.clone()),
                            ),
                        None => div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(if factory {
                                field_label_info(
                                    "Project",
                                    "new-task-projects-info",
                                    "The factory runs single-project tasks, so a factory run picks one project.",
                                    hx,
                                )
                            } else {
                                field_label_info(
                                    "Projects",
                                    "new-task-projects-info",
                                    "The projects the task works in. With two or more, a coordinator agent \
                                     delegates to each project's agent over A2A.",
                                    hx,
                                )
                            })
                            .child(self.render_new_task_projects(list_w, hx, cx)),
                    })
        };
        let primary_label = match (primary, is_worktree) {
            (NewTaskPrimary::Next, _) => "Next",
            (NewTaskPrimary::Create, true) => "Create worktree",
            (NewTaskPrimary::Create, false) => "Create",
        };
        let primary_id = match primary {
            NewTaskPrimary::Next => "new-task-next",
            NewTaskPrimary::Create => "new-task-create",
        };
        let card = card
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .mt_1()
                        .child(
                            dialog_secondary(modal_button("new-task-cancel", "Cancel", hx), hx)
                                .child("Cancel")
                                .on_click(
                                    cx.listener(|ws, _, window, cx| ws.close_new_task(window, cx)),
                                ),
                        )
                        .when(step == NewTaskStep::Workflow, |d| {
                            d.child(
                                dialog_secondary(modal_button("new-task-back", "Back", hx), hx)
                                    .child("Back")
                                    .on_click(cx.listener(|ws, _, window, cx| ws.new_task_back(window, cx))),
                            )
                        })
                        .child(
                            modal_button(primary_id, primary_label, hx)
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(34.0))
                            .rounded_md()
                            .border_1()
                            .border_color(hx.accent)
                            .bg(tint(hx.accent, 0.16))
                            .text_sm()
                            .text_color(hx.accent)
                            .cursor_pointer()
                            .hover(|d| d.border_color(hx.accent).text_color(hx.accent))
                            .child(primary_label)
                            .on_click(cx.listener(
                                |ws, _, window, cx| {
                                    ws.submit_new_task(window, cx);
                                },
                            )),
                        ),
                )
                .child(dialog.focus.end());

        div()
            .id("new-task-backdrop")
            // Occlude, not just catch clicks: without it the elements under
            // an overlay still hover, and their tooltips show through it.
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|ws, _, window, cx| {
                ws.close_new_task(window, cx);
            }))
            .child(card)
            .into_any_element()
    }

    /// Info control — name vs brief vs home vs multi-project context.
    fn render_new_task_info(&self, hx: &HarnessTheme, is_worktree: bool) -> impl IntoElement {
        div()
            .id("new-task-info")
            .size(px(20.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_color(hx.tx1)
            .cursor_default()
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .tooltip(tip(if is_worktree {
                "Creates a git worktree of this project on its own branch and runs the project's setup scripts. It is listed under the project, not under TASKS."
            } else {
                "Name labels the effort. Brief is the starting prompt injected into agents. Multi-project tasks get a coordinator agent that delegates to each project's agent over A2A. Project AGENTS.md is never overwritten."
            }))
            .child("ⓘ")
    }

    /// The workflow step's first line: the task the run is for.
    fn render_new_task_summary(&self, hx: &HarnessTheme, cx: &App) -> impl IntoElement {
        let name = self
            .new_task
            .as_ref()
            .map(|d| d.name.read(cx).text(cx).trim().to_string())
            .unwrap_or_default();
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .text_sm()
            .child(div().flex_none().text_color(hx.tx2).child("Factory run for"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(name),
            )
    }

    /// The workflow step's "Workflow" dropdown, its permission level on the
    /// box, the Agent dropdown, then the Review agent dropdown when the
    /// workflow reviews.
    fn render_new_task_workflows(&self, list_w: Pixels, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::workspace::workflow_edit::permissions_warning;
        let bp = self.new_task_workflow();
        let chosen = bp.map(|w| w.name.clone()).unwrap_or_default();
        let permissions = bp.map(|bp| bp.permissions);
        let rows = self
            .factory
            .workflows
            .iter()
            .map(|w| MenuRow {
                label: w.name.clone().into(),
                detail: None,
                icon: None,
                chosen: w.name == chosen,
                unavailable: false,
            })
            .collect();
        let shown = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().truncate().child(chosen.clone()))
            .children(permissions.map(|p| permissions_tag(p, hx)));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label_info(
                "Workflow",
                "new-task-workflow-info",
                "The stages the run goes through. Guarded: agents start with their usual permission \
                 prompts. Unattended: they run without asking.",
                hx,
            ))
            .child(self.render_menu(
                NewTaskMenu::Workflow,
                "Workflow",
                false,
                shown.into_any_element(),
                chosen,
                rows,
                list_w,
                hx,
                cx,
            ))
            // A safety warning, so in plain view rather than an ⓘ.
            .children(
                permissions
                    .and_then(permissions_warning)
                    .map(|w| div().text_xs().text_color(hx.amber).child(w)),
            )
            .child(self.render_new_task_primary_agent(list_w, hx, cx))
            .children(self.render_new_task_review_agent(list_w, hx, cx))
    }

    /// "Agent": the agent the run's task runs on, and with it every stage
    /// without an agent of its own. Starts on the default agent; a workflow
    /// whose stages all name their agent shows that one, fixed.
    fn render_new_task_primary_agent(&self, list_w: Pixels, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        use crate::workspace::factory::fixed_task_agent;
        let label = field_label_info(
            "Agent",
            "new-task-agent-info",
            "The agent that does the work. Each stage runs on it unless the workflow names another \
             agent for that stage.",
            hx,
        );
        let col = div().flex().flex_col().gap_1().mt_2().child(label);
        let chosen = self.new_task_run_agent();
        let default = default_enabled_agent(&self.prefs);
        // Every agent on in Settings is listed; one the factory cannot run
        // says why and is not picked.
        let row = |kind: &AgentKind, chosen: bool| {
            let unavailable = self.new_task_agent_unavailable(kind);
            let detail = match unavailable {
                Some(why) => Some(SharedString::from(why)),
                None => (Some(kind) == default.as_ref()).then(|| SharedString::from("default")),
            };
            MenuRow {
                label: agent_display(kind).into(),
                detail,
                icon: Some(agent_icon(kind, 14.0)),
                chosen,
                unavailable: unavailable.is_some(),
            }
        };
        // The workflow names every stage's agent: nothing to pick.
        if let Some(fixed) = self.new_task_workflow().and_then(fixed_task_agent) {
            let shown = menu_row_content(
                MenuRow { detail: Some("set by the workflow".into()), ..row(&fixed, true) },
                hx,
            );
            return col
                .child(
                    div()
                        .id("new-task-agent-fixed")
                        .role(gpui::Role::Label)
                        .aria_label(format!("Agent: {}, set by the workflow", agent_display(&fixed)))
                        .flex()
                        .items_center()
                        .w_full()
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded_md()
                        .border_1()
                        .border_color(hx.border)
                        .bg(hx.bg1)
                        .text_sm()
                        .text_color(hx.tx1)
                        .child(shown),
                )
                .into_any_element();
        }
        let choices = self.new_task_primary_choices();
        if choices.is_empty() {
            return col
                .child(
                    div()
                        .text_xs()
                        .text_color(hx.amber)
                        .child("No enabled agent the Factory can run. Install one or turn it on in Settings."),
                )
                .into_any_element();
        }
        let rows: Vec<MenuRow> = choices.iter().map(|k| row(k, Some(k) == chosen.as_ref())).collect();
        let (shown, said) = match chosen.as_ref().filter(|k| choices.contains(k)) {
            Some(kind) => (menu_row_content(row(kind, true), hx), agent_display(kind)),
            None => (div().child("Pick an agent").into_any_element(), "Pick an agent".to_string()),
        };
        col.child(self.render_menu(NewTaskMenu::Agent, "Agent", false, shown, said, rows, list_w, hx, cx))
            .into_any_element()
    }

    /// "Ticket", while signed in to Linear or gh: the picked ticket or issue
    /// with ✕ (and what blocks a Linear one), else a search box and what both
    /// sources found, Linear's first (with nothing typed, the open ones with
    /// the factory label). ↑/↓ move through them and Enter picks one.
    fn render_new_task_ticket(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A Linear sign-in that is gone is said here even with no source
        // left, so the section never disappears and takes the warning along,
        // and a picked ticket stays in view with its ✕ (it goes with the
        // task on submit).
        let warning = self.linear.warning();
        let dialog = self.new_task.as_ref()?;
        let body = ticket_body(self.ticket_sources(), warning.is_some(), dialog.picked.is_some())?;
        let loading = self.linear.loading || self.github.loading;
        let label = div()
            .flex()
            .items_center()
            .gap_2()
            .child(field_label_info(
                "Ticket",
                "new-task-ticket-info",
                "Searches Linear tickets and the chosen projects' GitHub issues: by words, a team key (MIN), a \
                 ticket number (MIN-5) or an issue number (#123 finds a GitHub issue). With nothing typed, it \
                 lists the open ones with the factory label. ↑↓ move, Enter picks. Picking one names the task \
                 and fills the brief.",
                hx,
            ))
            .when(loading, |d| d.child(div().text_xs().text_color(hx.tx2).child("Loading…")));
        let mut col = div().flex().flex_col().gap_1().child(label);
        if let Some(warning) = warning {
            let action = if self.linear.signing_in { "Signing in…" } else { "Sign in with Linear" };
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_xs().text_color(hx.amber).child(warning))
                    .child(
                        modal_button("new-task-linear-sign-in", "Sign in with Linear", hx)
                            .flex_none()
                            .px_2()
                            .py_0p5()
                            .text_xs()
                            .text_color(hx.tx1)
                            .cursor_pointer()
                            .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
                            .child(action)
                            .on_click(cx.listener(|ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.linear_sign_in(cx);
                            })),
                    ),
            );
        }
        if body == TicketBody::Warning {
            return Some(col.into_any_element());
        }
        // `owner/` only tells issues apart when they come from several repos.
        let full_repo = self.github_repo_dirs().len() > 1;
        if let Some(picked) = &dialog.picked {
            let summary = match &picked.ticket {
                Picked::Linear(t) => self.ticket_summary(t, &t.blocked_by, hx),
                Picked::GitHub { issue, .. } => issue_summary(issue, full_repo, hx),
            };
            let card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(hx.border2)
                .bg(hx.bg0)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(summary.flex_1().min_w_0())
                        .child(
                            modal_button("new-task-ticket-drop", format!("Drop {}", picked.ticket.label()), hx)
                                .flex_none()
                                .child("✕")
                                .on_click(cx.listener(|ws, _, window, cx| {
                                    cx.stop_propagation();
                                    ws.drop_picked(window, cx);
                                })),
                        ),
                );
            return Some(col.child(card).into_any_element());
        }
        let input = div()
            .on_action(cx.listener(|ws, _: &zed_actions::editor::MoveUp, _, cx| ws.ticket_step_highlight(false, cx)))
            .on_action(cx.listener(|ws, _: &zed_actions::editor::MoveDown, _, cx| ws.ticket_step_highlight(true, cx)))
            .on_action(cx.listener(|ws, _: &::menu::Confirm, window, cx| {
                // With no result, Enter submits the dialog as anywhere else.
                if !ws.ticket_pick_highlighted(window, cx) {
                    cx.propagate();
                }
            }))
            .child(dialog_input(task_input("Ticket", &dialog.ticket_query, false, None, hx, cx)));
        col = col.child(input);
        // Every row found, in a box about five rows high, the rest a scroll
        // away. Rows are the list's only children, in highlight order, so
        // ↑/↓ can scroll to one by its index.
        let mut list = div()
            .id("new-task-tickets")
            .track_scroll(&self.linear.list_scroll)
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .max_h(px(280.0))
            .overflow_y_scroll()
            .rounded_md()
            .border_1()
            .border_color(hx.border)
            .bg(hx.bg0);
        let row = |i: usize, aria: String| {
            modal_control(("new-task-ticket", i), aria, gpui::Role::Button, hx)
                .flex()
                .items_start()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_sm()
                .cursor_pointer()
                .when(i == self.linear.highlight, |d| d.bg(hx.surface_hover))
                .hover(|d| d.bg(hx.surface_hover))
        };
        for (i, t) in self.linear.results.iter().enumerate() {
            let pick = t.identifier.clone();
            list = list.child(
                row(i, format!("Linear ticket {}: {}", t.identifier, t.title))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.linear_pick(pick.clone(), window, cx);
                    }))
                    .child(source_tag("Linear", hx))
                    .child(
                        self.ticket_summary(t, self.linear.blockers.get(&t.identifier).map_or(&[], Vec::as_slice), hx)
                            .flex_1()
                            .min_w_0(),
                    ),
            );
        }
        let above = self.linear.results.len();
        for (j, issue) in self.github.results.iter().enumerate() {
            // By URL, not index: a search may replace the rows between this
            // frame and the click.
            let url = issue.url.clone();
            list = list.child(
                row(above + j, format!("GitHub issue {}#{}: {}", issue.repo, issue.number, issue.title))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(i) = ws.github.results.iter().position(|i| i.url == url) {
                            ws.github_pick(i, window, cx);
                        }
                    }))
                    .child(source_tag("GitHub", hx))
                    .child(issue_summary(issue, full_repo, hx).flex_1().min_w_0()),
            );
        }
        if above + self.github.results.len() > 0 {
            col = col.child(list);
        }
        // A source's "nothing found" says nothing while the other lists rows.
        let linear_note = self
            .linear
            .note
            .clone()
            .filter(|_| !(self.linear.none_found && !self.github.results.is_empty()));
        let github_note = self.github.shown_note(
            &self.prefs.linear_label,
            !self.linear.results.is_empty(),
            self.linear.signed_in == Some(true),
        );
        for note in linear_note.into_iter().chain(github_note) {
            col = col.child(div().text_xs().text_color(hx.tx2).child(note));
        }
        Some(col.into_any_element())
    }

    /// A ticket as the picker shows it: its number and title with its status
    /// and assignee, then its labels in Linear's colors, then what blocks it
    /// right now (`blocked`, its open blockers).
    fn ticket_summary(&self, t: &::linear::Ticket, blocked: &[::linear::Linked], hx: &HarnessTheme) -> gpui::Div {
        let line_h = px(18.0);
        let top = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .line_height(line_h)
                    .font_family(hx.font_mono)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.accent)
                    .child(t.identifier.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .line_height(line_h)
                    .text_color(hx.tx0)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(t.title.clone()),
            )
            .when_some(t.state.clone(), |d, state| d.child(status_chip(state, t.state_type.as_deref(), hx)))
            .children(self.assignee_avatar(t, hx));
        let mut summary = div().flex().flex_col().gap_1().child(top);
        if !t.labels.is_empty() {
            let mut labels = div().flex().flex_wrap().gap_x_3().gap_y_0p5();
            for name in &t.labels {
                let color = self.linear.label_colors.get(name).map_or(hx.tx2, |c| gpui::rgb(*c));
                labels = labels.child(label_tag(name.clone(), color, hx));
            }
            summary = summary.child(labels);
        }
        if !blocked.is_empty() {
            summary = summary.child(blocked_by_note(&t.identifier, blocked, hx));
        }
        summary
    }

    /// The assignee's photo, from Linear once it has loaded, else their
    /// initials; nothing for an unassigned ticket.
    fn assignee_avatar(&self, t: &::linear::Ticket, hx: &HarnessTheme) -> Option<gpui::Stateful<gpui::Div>> {
        let name = t.assignee.as_ref()?;
        let size = px(18.0);
        let photo = t.assignee_id.as_ref().and_then(|id| self.linear.avatars.get(id)).cloned().flatten();
        let circle = div()
            .id(gpui::SharedString::from(format!("assignee-{}", t.identifier)))
            .role(gpui::Role::Image)
            .aria_label(format!("Assigned to {name}"))
            .flex_none()
            .size(size)
            .rounded_full()
            .overflow_hidden();
        Some(match photo {
            Some(image) => circle.child(gpui::img(image).size(size).rounded_full()),
            None => circle
                .flex()
                .items_center()
                .justify_center()
                .bg(tint(hx.accent, 0.2))
                .text_color(hx.accent)
                .text_size(px(9.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(::linear::initials(name)),
        })
    }

    /// "Review agent", for a workflow with a review stage: who runs it, each
    /// with its agent's icon, and the agent "Other agent" and "Same as the
    /// task" come to.
    fn render_new_task_review_agent(&self, list_w: Pixels, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::workspace::factory::has_review_stage;
        if !self.new_task_workflow().is_some_and(has_review_stage) {
            return None;
        }
        let chosen = self.new_task.as_ref()?.review_agent.clone();
        // "Other agent" and "Same as the task" follow the Agent dropdown.
        let task_kind = self.new_task_run_agent();
        let choices = self.new_task_review_choices();
        let row = |choice: &Option<String>, label: &str| {
            let kind = review_kind(choice.as_deref(), task_kind.as_ref());
            // A named agent's label is its name already.
            let named = choice.as_deref().is_some_and(|c| c != "same");
            // A named agent the factory cannot run is listed, saying why.
            let unavailable = kind.as_ref().filter(|_| named).and_then(|k| self.new_task_agent_unavailable(k));
            let detail = match unavailable {
                Some(why) => Some(SharedString::from(why)),
                None => kind
                    .as_ref()
                    .filter(|_| !named)
                    .map(|k| SharedString::from(agent_display(k))),
            };
            MenuRow {
                label: label.to_string().into(),
                detail,
                icon: kind.map(|k| agent_icon(&k, 14.0)),
                chosen: *choice == chosen,
                unavailable: unavailable.is_some(),
            }
        };
        let rows: Vec<MenuRow> = choices.iter().map(|(choice, label)| row(choice, label)).collect();
        let (shown, said) = match choices.iter().find(|(choice, _)| *choice == chosen) {
            Some((choice, label)) => {
                let r = row(choice, label);
                let said = match &r.detail {
                    Some(d) => format!("{label} ({d})"),
                    None => label.clone(),
                };
                (menu_row_content(r, hx), said)
            }
            None => (div().child("Pick an agent").into_any_element(), "Pick an agent".to_string()),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .mt_2()
                .child(field_label_info(
                    "Review agent",
                    "new-task-review-agent-info",
                    "Who runs the workflow's review stage. Other agent is not the one picked above, \
                     for a second opinion.",
                    hx,
                ))
                .child(self.render_menu(NewTaskMenu::ReviewAgent, "Review agent", false, shown, said, rows, list_w, hx, cx))
                .into_any_element(),
        )
    }

    /// The workflow step's stages under "Ask me before moving on": each
    /// stage's name and its tick. A split stage's (the plan's) is ticked and
    /// disabled: the plan always waits for the owner.
    fn render_new_task_approvals(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let bp = self.new_task_workflow();
        let rows = bp.map(crate::workspace::factory::approval_rows).unwrap_or_default();
        if rows.is_empty() {
            return div();
        }
        let marks = self.new_task.as_ref().map(|d| &d.approvals);
        let mut col = div().flex().flex_col().gap_0p5().child(field_label_info(
            "Ask me before moving on",
            "new-task-approvals-info",
            "A ticked stage waits for your approval before the run moves on. A plan that splits the \
             work always waits.",
            hx,
        ));
        for (i, (stage, _)) in rows.into_iter().enumerate() {
            let locked = bp.is_some_and(|bp| crate::workspace::factory::approval_locked(bp, &stage));
            let on = locked || marks.and_then(|m| m.get(&stage)).copied().unwrap_or(false);
            let name = stage.clone();
            col = col.child(
                // The whole row is the tick: one tab stop, one click target.
                modal_control(
                    ("new-task-approval", i),
                    format!("Ask me before moving on: {stage}"),
                    gpui::Role::CheckBox,
                    hx,
                )
                .aria_toggled(toggled(on))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .h(px(30.0))
                .px_2()
                .when(locked, |d| d.opacity(0.6).tooltip(tip("The plan always waits for your approval")))
                .when(!locked, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover))
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.toggle_new_task_approval(&name, cx);
                        }))
                })
                .child(div().min_w_0().truncate().text_sm().text_color(hx.tx1).child(stage))
                .child(checkbox_box(on, hx)),
            );
        }
        col
    }

    /// "Projects": the ticked projects on the box, every project in its list.
    /// A factory run picks one.
    fn render_new_task_projects(&self, list_w: Pixels, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let summary = projects_summary(&self.new_task_repos);
        let rows = self
            .data
            .repos
            .iter()
            .map(|r| MenuRow {
                label: r.name.clone().into(),
                detail: None,
                icon: None,
                chosen: self.new_task_repos.contains(&r.name),
                unavailable: false,
            })
            .collect();
        let shown = div().flex_1().min_w_0().truncate().child(summary.clone()).into_any_element();
        let multi = !self.new_task_single_project();
        self.render_menu(NewTaskMenu::Projects, "Projects", multi, shown, summary, rows, list_w, hx, cx)
    }

    /// One of the dialog's dropdowns: a box showing `shown` (`said` to screen
    /// readers) with ▾, and while open its list of `rows` under it, drawn over
    /// the card. A `multi` list ticks rows (checkboxes, and it stays open);
    /// otherwise the chosen row has a ✓ and a pick closes it. With the box
    /// focused, ↓/↑ open the list and move through it, Space or Enter picks
    /// the highlighted row, and Esc or Tab closes it.
    #[allow(clippy::too_many_arguments)]
    fn render_menu(
        &self,
        menu: NewTaskMenu,
        name: &'static str,
        multi: bool,
        shown: AnyElement,
        said: String,
        rows: Vec<MenuRow>,
        list_w: Pixels,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(dialog) = self.new_task.as_ref() else {
            return div().into_any_element();
        };
        let open = dialog.menu == Some(menu);
        let highlight = dialog.menu_highlight;
        let is_open = move |ws: &HarnessWorkspace| ws.new_task.as_ref().is_some_and(|d| d.menu == Some(menu));
        let mut button = modal_control(("new-task-menu", menu as usize), format!("{name}: {said}"), gpui::Role::ComboBox, hx)
            .aria_expanded(open)
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(px(34.0))
            .px(px(10.0))
            .bg(hx.bg0)
            .border_color(if open { hx.accent } else { hx.border2 })
            .text_sm()
            .text_color(hx.tx0)
            .cursor_pointer()
            .capture_any_mouse_down(cx.listener(|ws, ev: &MouseDownEvent, _, _| {
                if let Some(dialog) = ws.new_task.as_mut() {
                    dialog.menu_press = Some(ev.position);
                }
            }))
            .on_click(cx.listener(move |ws, ev: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                let open = is_open(ws);
                match ev {
                    // Enter is `menu::Confirm`'s, below.
                    gpui::ClickEvent::Keyboard(k) if k.button == gpui::KeyboardButton::Enter => {}
                    gpui::ClickEvent::Keyboard(_) if open => ws.pick_new_task_menu(None, cx),
                    _ => ws.set_new_task_menu((!open).then_some(menu), cx),
                }
            }))
            .on_key_down(cx.listener(move |ws, ev: &gpui::KeyDownEvent, _, cx| {
                let down = match ev.keystroke.key.as_str() {
                    "down" => true,
                    "up" => false,
                    _ => return,
                };
                if ev.keystroke.modifiers.modified() {
                    return;
                }
                cx.stop_propagation();
                if is_open(ws) {
                    ws.step_new_task_menu(down, cx);
                } else {
                    ws.set_new_task_menu(Some(menu), cx);
                }
            }))
            // Open, Enter picks and Esc closes the list; closed, both reach
            // the dialog (Create or Next, Cancel).
            .on_action(cx.listener(move |ws, _: &::menu::Confirm, _, cx| {
                if is_open(ws) {
                    ws.pick_new_task_menu(None, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(move |ws, _: &::menu::Cancel, _, cx| {
                if is_open(ws) {
                    ws.set_new_task_menu(None, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|ws, _: &crate::FocusNextModalControl, _, cx| {
                ws.set_new_task_menu(None, cx);
                cx.propagate();
            }))
            .on_action(cx.listener(|ws, _: &crate::FocusPreviousModalControl, _, cx| {
                ws.set_new_task_menu(None, cx);
                cx.propagate();
            }))
            .child(shown)
            .child(div().flex_none().text_xs().text_color(hx.tx2).child("▾"));
        if !open {
            return button.into_any_element();
        }
        let mut list = div()
            .id(("new-task-menu-list", menu as usize))
            .role(gpui::Role::ListBox)
            .aria_label(name)
            .w(list_w)
            .max_h(px(264.0))
            .overflow_y_scroll()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5()
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                // A press on a box toggles a list in its click.
                let on_box = ws.new_task.as_mut().and_then(|d| d.menu_press.take()) == Some(ev.position);
                if !on_box && is_open(ws) {
                    ws.set_new_task_menu(None, cx);
                }
            }));
        for (i, row) in rows.into_iter().enumerate() {
            let chosen = row.chosen;
            let unavailable = row.unavailable;
            let aria = match (&row.detail, unavailable) {
                (Some(why), true) => format!("{}, unavailable: {why}", row.label),
                _ => row.label.to_string(),
            };
            list = list.child(
                div()
                    .id(gpui::SharedString::from(format!("new-task-menu-{}-{i}", menu as usize)))
                    .role(gpui::Role::ListBoxOption)
                    .aria_label(aria)
                    .aria_selected(chosen)
                    .when(i == highlight, |d| d.aria_active_descendant().bg(hx.surface_hover))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(32.0))
                    .px_2()
                    .rounded_md()
                    .when(unavailable, |d| d.opacity(0.6))
                    .when(!unavailable, |d| d.cursor_pointer().hover(|d| d.bg(hx.surface_hover)))
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.pick_new_task_menu(Some(i), cx);
                    }))
                    .when(multi, |d| d.child(checkbox_box(chosen, hx)))
                    .child(menu_row_content(row, hx))
                    .when(!multi && chosen, |d| {
                        d.child(div().flex_none().text_sm().text_color(hx.accent).child("✓"))
                    }),
            );
        }
        // Inside the focused box, so its highlighted row is what a screen
        // reader announces; drawn over the card and not clipped by it.
        button = button.child(crate::workspace::dropdown(list, crate::workspace::DropAlign::Left));
        button.into_any_element()
    }
}

/// "Run as factory": the quit prompt's checkbox look, in the modal's tab
/// order, with what a run does in the ⓘ beside it.
fn render_factory_checkbox(
    on: bool,
    hx: &HarnessTheme,
    cx: &mut Context<HarnessWorkspace>,
) -> impl IntoElement {
    let checkbox = modal_control("new-task-factory", "Run as factory", gpui::Role::CheckBox, hx)
        .aria_toggled(toggled(on))
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_1()
        .py_0p5()
        .cursor_pointer()
        .on_click(cx.listener(|ws, _, _, cx| {
            cx.stop_propagation();
            ws.toggle_new_task_factory(cx);
        }))
        .child(checkbox_box(on, hx))
        .child(div().text_sm().text_color(hx.tx1).child("Run as factory"));
    div().flex().items_center().gap_1().child(checkbox).child(info_blurb(
        "new-task-factory-info",
        "Triage, implement and open a draft PR on its own, in fresh agent tabs. You pick the \
         workflow on the next step.",
        hx,
    ))
}

/// A field's label.
fn field_label(label: &'static str, hx: &HarnessTheme) -> gpui::Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(hx.tx2)
        .child(label)
}

/// A field's label with an ⓘ after it, holding the field's help: the dialog
/// keeps help in these rather than in lines under its fields.
fn field_label_info(label: &'static str, id: &'static str, info: &'static str, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(field_label(label, hx))
        .child(info_blurb(id, info, hx))
}

/// An ⓘ that shows `text` on hover, and gives it to screen readers.
fn info_blurb(id: &'static str, text: &'static str, hx: &HarnessTheme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(gpui::Role::Note)
        .aria_label(text)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(16.0))
        .rounded_full()
        .text_xs()
        .text_color(hx.tx2)
        .cursor_default()
        .hover(|d| d.text_color(hx.tx0))
        .tooltip(tip(text))
        .child("ⓘ")
}

/// A row of one of the dialog's dropdowns.
struct MenuRow {
    label: SharedString,
    /// Muted text after the label: the agent "Other agent" comes to.
    detail: Option<SharedString>,
    icon: Option<AnyElement>,
    chosen: bool,
    /// Listed but not picked: greyed, its detail saying why.
    unavailable: bool,
}

/// A dropdown row's icon, label and detail, as its list and its box show it.
fn menu_row_content(row: MenuRow, hx: &HarnessTheme) -> AnyElement {
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_2()
        .children(row.icon.map(|icon| div().flex_none().flex().items_center().child(icon)))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(if row.unavailable { hx.tx2 } else { project_name_color(row.chosen, hx) })
                .child(row.label),
        )
        .children(row.detail.map(|d| div().flex_none().text_xs().text_color(hx.tx2).child(d)))
        .into_any_element()
}

/// The agent a review choice comes to on a task of `task_kind`: the
/// workflow's other agent for `None` (Codex, or Claude Code on a Codex task),
/// the task's for `same`, else the named one.
fn review_kind(choice: Option<&str>, task_kind: Option<&AgentKind>) -> Option<AgentKind> {
    match choice {
        None => task_kind.map(|k| {
            if *k == AgentKind::Codex {
                AgentKind::ClaudeCode
            } else {
                AgentKind::Codex
            }
        }),
        Some("same") => task_kind.cloned(),
        Some(name) => Some(AgentKind::from(name)),
    }
}

/// A workflow's permission level as a small tag on its box: Unattended in
/// amber.
fn permissions_tag(permissions: ::factory::Permissions, hx: &HarnessTheme) -> gpui::Div {
    let color = match permissions {
        ::factory::Permissions::Guarded => hx.tx2,
        ::factory::Permissions::Unattended => hx.amber,
    };
    div()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(tint(color, 0.14))
        .text_xs()
        .text_color(color)
        .child(crate::workspace::factory_board::permissions_label(permissions))
}

/// What the Projects box says: the ticked projects, the first two by name.
fn projects_summary(repos: &[String]) -> String {
    match repos {
        [] => "Pick a project".to_string(),
        [one] => one.clone(),
        [a, b] => format!("{a}, {b}"),
        [a, b, rest @ ..] => format!("{a}, {b} + {} more", rest.len()),
    }
}

/// Why the chosen workflow could not start, under where it was asked for.
fn refusal_note(refusal: String, hx: &HarnessTheme) -> gpui::Stateful<gpui::Div> {
    div()
        .id("new-task-factory-error")
        .role(gpui::Role::Alert)
        .aria_label(refusal.clone())
        .text_xs()
        .text_color(hx.red)
        .child(refusal)
}

/// A button of the dialog's row other than its primary one (Cancel, Back).
fn dialog_secondary(button: gpui::Stateful<gpui::Div>, hx: &HarnessTheme) -> gpui::Stateful<gpui::Div> {
    button
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .h(px(34.0))
        .rounded_md()
        .border_1()
        .border_color(hx.border2)
        .bg(hx.surface)
        .text_sm()
        .text_color(hx.tx0)
        .cursor_pointer()
        .hover(|d| d.border_color(hx.border).text_color(hx.tx0))
}

/// The dialog's width (narrower windows cap it).
const DIALOG_W: f32 = 600.0;

/// A one-line box of the dialog (Name, Branch), at its size.
fn dialog_input(input: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    input.h(px(34.0)).px(px(10.0))
}

/// The Brief's box: as many lines as its editor shows (five or more).
fn dialog_box(input: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    input.min_h(px(0.0)).max_h(px(320.0)).px(px(10.0)).py(px(7.0))
}

/// A project name's colour: every name stays readable (`tx1`), the ticked
/// ones are brighter (`tx0`).
fn project_name_color(included: bool, hx: &HarnessTheme) -> gpui::Rgba {
    if included {
        hx.tx0
    } else {
        hx.tx1
    }
}

/// The checkbox square the quit prompt and this dialog share.
pub(super) fn checkbox_box(on: bool, hx: &HarnessTheme) -> gpui::Div {
    div()
        .size(px(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(if on { hx.accent } else { hx.border2 })
        .when(on, |d| d.bg(hx.accent))
        .when(on, |d| {
            d.child(
                div()
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .line_height(px(14.0))
                    .text_color(rgb(0xffffff))
                    .child("✓"),
            )
        })
}

/// Largest image a brief takes, in bytes.
pub(crate) const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Most images a brief takes.
pub(crate) const MAX_BRIEF_IMAGES: usize = 10;

/// Whether `path` names an image a brief takes, by its extension.
fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|ext| matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp"))
}

/// The file name a refusal note names.
fn shown_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Whether a brief takes the image at `path`, `size` bytes: a PNG, JPEG,
/// GIF or WebP of at most 20 MB. `Err` is the note saying why not.
pub(crate) fn accept_image(path: &Path, size: u64) -> Result<(), String> {
    let name = shown_name(path);
    if !has_image_extension(path) {
        return Err(format!("‘{name}’ is not an image (PNG, JPEG, GIF or WebP)"));
    }
    if size > MAX_IMAGE_BYTES {
        return Err(format!("‘{name}’ is over 20 MB"));
    }
    Ok(())
}

/// Whether a brief that already has `have` images takes one more.
pub(crate) fn accept_image_count(have: usize) -> Result<(), String> {
    if have >= MAX_BRIEF_IMAGES {
        return Err(format!("A brief takes at most {MAX_BRIEF_IMAGES} images"));
    }
    Ok(())
}

/// What a paste into the Brief takes.
pub(crate) enum BriefPaste<'a> {
    /// The editor's own text paste.
    Text,
    /// Files copied in Finder, at least one of them an image.
    Files(Vec<PathBuf>),
    /// An image with no file behind it.
    Image(&'a gpui::Image),
}

/// What a paste of clipboard `entries` into the Brief takes: copied files
/// when one is an image (Finder adds their paths as text too), else any
/// text (Windows gives a spreadsheet copy as text and an image), else an
/// image, else nothing but the editor's text paste.
pub(crate) fn brief_paste(entries: &[gpui::ClipboardEntry]) -> BriefPaste<'_> {
    let paths: Vec<PathBuf> = entries
        .iter()
        .filter_map(|entry| match entry {
            gpui::ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
            _ => None,
        })
        .flatten()
        .collect();
    if paths.iter().any(|p| has_image_extension(p)) {
        return BriefPaste::Files(paths);
    }
    if entries
        .iter()
        .any(|entry| matches!(entry, gpui::ClipboardEntry::String(_)))
    {
        return BriefPaste::Text;
    }
    entries
        .iter()
        .find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                Some(BriefPaste::Image(image))
            }
            _ => None,
        })
        .unwrap_or(BriefPaste::Text)
}

/// A pasted image as the brief keeps it: PNG, JPEG, GIF and WebP as they
/// are; BMP (Windows screenshots) and TIFF converted to PNG. `None` for
/// other kinds, or a BMP or TIFF that does not decode.
pub(crate) fn pasted_image(
    format: gpui::ImageFormat,
    bytes: &[u8],
) -> Option<(gpui::ImageFormat, Vec<u8>)> {
    use gpui::ImageFormat;
    let source = match format {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp => {
            return Some((format, bytes.to_vec()));
        }
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        _ => return None,
    };
    let decoded = image::load_from_memory_with_format(bytes, source).ok()?;
    let mut png = std::io::Cursor::new(Vec::new());
    decoded.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some((ImageFormat::Png, png.into_inner()))
}

/// The name of the `n`th image pasted into a brief (it has no file).
pub(crate) fn pasted_name(n: usize) -> String {
    format!("pasted-{n}.png")
}

pub(super) fn task_input(
    label: &'static str,
    editor: &Entity<Editor>,
    multiline: bool,
    error: Option<&str>,
    hx: &HarnessTheme,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let focus = editor.focus_handle(cx).tab_stop(true);
    let border = if error.is_some() { hx.red } else { hx.border2 };
    div()
        .id(label)
        .role(if multiline {
            gpui::Role::MultilineTextInput
        } else {
            gpui::Role::TextInput
        })
        .aria_label(label)
        .aria_value(editor.read(cx).text(cx))
        .when_some(error, |d, error| d.aria_description(error.to_string()))
        .track_focus(&focus)
        .key_context("HarnessInput")
        .flex()
        .w_full()
        .when(multiline, |d| {
            d.flex_col().min_h(px(72.0)).max_h(px(160.0)).py_1()
        })
        .when(!multiline, |d| d.items_center().h(px(22.0)))
        .px_1p5()
        .rounded_md()
        .bg(hx.bg0)
        .border_1()
        .border_color(border)
        .focus(|d| d.border_color(if error.is_some() { hx.red } else { hx.accent }))
        .text_sm()
        .text_color(hx.tx0)
        .child(editor.clone())
}

/// A small rounded chip: a dot in `color`, then `text`.
fn chip(text: String, color: gpui::Rgba, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px_1p5()
        .rounded_full()
        .border_1()
        .border_color(hx.border)
        .text_xs()
        .text_color(hx.tx1)
        .child(div().flex_none().size(px(7.0)).rounded_full().bg(color))
        .child(text)
}

/// Where a picker row came from: `Linear` or `GitHub`, small and muted.
fn source_tag(source: &'static str, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex_none()
        .w(px(44.0))
        .text_size(px(10.0))
        .line_height(px(18.0))
        .text_color(hx.tx2)
        .child(source)
}

/// A GitHub issue as the picker shows it: `repo#n` (`owner/repo#n` with
/// `full_repo`, when issues come from several repos) and its title with its
/// state and assignee's login, then its labels (GitHub's colors aren't read,
/// so plain).
fn issue_summary(issue: &::forge::Issue, full_repo: bool, hx: &HarnessTheme) -> gpui::Div {
    let line_h = px(18.0);
    let repo = if full_repo { issue.repo.as_str() } else { issue.repo.rsplit('/').next().unwrap_or(&issue.repo) };
    let (state, color) = if issue.open { ("Open", hx.green) } else { ("Closed", hx.tx2) };
    let top = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_none()
                .text_sm()
                .line_height(line_h)
                .font_family(hx.font_mono)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.accent)
                .child(format!("{repo}#{}", issue.number)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .line_height(line_h)
                .text_color(hx.tx0)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(issue.title.clone()),
        )
        .child(chip(state.to_string(), color, hx).bg(tint(color, 0.12)))
        .when_some(issue.assignee.clone(), |d, login| {
            d.child(div().flex_none().text_xs().text_color(hx.tx1).child(format!("@{login}")))
        });
    let mut summary = div().flex().flex_col().gap_1().child(top);
    if !issue.labels.is_empty() {
        let mut labels = div().flex().flex_wrap().gap_1();
        for name in &issue.labels {
            labels = labels.child(
                div()
                    .flex_none()
                    .px_1p5()
                    .rounded_full()
                    .border_1()
                    .border_color(hx.border)
                    .text_xs()
                    .text_color(hx.tx1)
                    .child(name.clone()),
            );
        }
        summary = summary.child(labels);
    }
    summary
}

/// A ticket label: a dot in its Linear color, then its name. No border or
/// padding, so the first dot lines up with the ticket number above it.
fn label_tag(text: String, color: gpui::Rgba, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .text_xs()
        .text_color(hx.tx1)
        .child(div().flex_none().size(px(7.0)).rounded_full().bg(color))
        .child(text)
}

/// A ticket's status as a chip. Linear doesn't send its states' colors, so
/// the theme's stand in by kind: in progress amber, done green, triage red,
/// the rest muted.
fn status_chip(state: String, state_type: Option<&str>, hx: &HarnessTheme) -> gpui::Div {
    let color = match state_type {
        Some("started") => hx.amber,
        Some("completed") => hx.green,
        Some("triage") => hx.red,
        _ => hx.tx2,
    };
    chip(state, color, hx).bg(tint(color, 0.12))
}

/// "Blocked by" and each of ticket `of`'s open blockers, by number and title.
fn blocked_by_note(of: &str, blockers: &[::linear::Linked], hx: &HarnessTheme) -> gpui::Stateful<gpui::Div> {
    let said = blockers.iter().map(|b| format!("{} {}", b.identifier, b.title)).collect::<Vec<_>>().join(", ");
    let mut note = div()
        .id(gpui::SharedString::from(format!("blocked-{of}")))
        .role(gpui::Role::Alert)
        .aria_label(format!("Blocked by {said}"))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_2()
        .gap_y_0p5()
        .px_2()
        .py_1()
        .rounded_sm()
        .bg(tint(hx.red, 0.12))
        .text_xs()
        .line_height(px(16.0))
        .child(div().flex_none().font_weight(gpui::FontWeight::SEMIBOLD).text_color(hx.red).child("Blocked by"));
    for b in blockers {
        note = note.child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                // The UI font, not mono: in one 16 px line the mono font's
                // glyphs sit about a pixel higher than the words beside them.
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(hx.red)
                        .child(b.identifier.clone()),
                )
                .child(div().text_color(hx.tx1).child(b.title.clone())),
        );
    }
    note
}

#[cfg(test)]
mod tests {
    use super::{
        BriefPaste, MAX_BRIEF_IMAGES, MAX_IMAGE_BYTES, accept_image, accept_image_count,
        brief_paste, pasted_image, pasted_name, project_name_color, projects_summary, review_kind,
    };
    use std::path::Path;

    #[test]
    fn accept_image_rules() {
        for name in ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.WebP"] {
            assert_eq!(accept_image(Path::new(name), 10), Ok(()), "{name}");
        }
        assert_eq!(
            accept_image(Path::new("/x/notes.pdf"), 10),
            Err("‘notes.pdf’ is not an image (PNG, JPEG, GIF or WebP)".to_string())
        );
        assert_eq!(
            accept_image(Path::new("/x/README"), 10),
            Err("‘README’ is not an image (PNG, JPEG, GIF or WebP)".to_string())
        );
        assert_eq!(MAX_IMAGE_BYTES, 20 * 1024 * 1024);
        assert_eq!(accept_image(Path::new("/x/big.png"), MAX_IMAGE_BYTES), Ok(()));
        assert_eq!(
            accept_image(Path::new("/x/big.png"), MAX_IMAGE_BYTES + 1),
            Err("‘big.png’ is over 20 MB".to_string())
        );
        assert_eq!(MAX_BRIEF_IMAGES, 10);
        assert_eq!(accept_image_count(9), Ok(()));
        assert_eq!(
            accept_image_count(10),
            Err("A brief takes at most 10 images".to_string())
        );
    }

    #[test]
    fn text_on_the_clipboard_pastes_as_text() {
        use gpui::{ClipboardEntry, ClipboardString, ExternalPaths, Image, ImageFormat};
        let text = || ClipboardEntry::String(ClipboardString::new("A1\tB1".into()));
        let image = || ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, b"png".to_vec()));
        let files = |path: &str| {
            ClipboardEntry::ExternalPaths(ExternalPaths(vec![std::path::PathBuf::from(path)].into()))
        };
        // Windows gives a spreadsheet copy as text and an image.
        assert!(matches!(brief_paste(&[image(), text()]), BriefPaste::Text));
        assert!(matches!(brief_paste(&[text()]), BriefPaste::Text));
        assert!(matches!(brief_paste(&[image()]), BriefPaste::Image(_)));
        // A Finder copy of an image file carries its path as text too.
        assert!(matches!(
            brief_paste(&[files("/x/shot.png"), text()]),
            BriefPaste::Files(paths) if paths == [std::path::PathBuf::from("/x/shot.png")]
        ));
        assert!(matches!(brief_paste(&[files("/x/notes.txt"), text()]), BriefPaste::Text));
        let empty = ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, Vec::new()));
        assert!(matches!(brief_paste(&[empty]), BriefPaste::Text));
    }

    #[test]
    fn pasted_bmp_and_tiff_become_png() {
        use gpui::ImageFormat;
        let encoded = |format: image::ImageFormat| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(2, 3, image::Rgb([200, 10, 10]))
                .write_to(&mut out, format)
                .unwrap();
            out.into_inner()
        };
        for (format, bytes) in [
            (ImageFormat::Bmp, encoded(image::ImageFormat::Bmp)),
            (ImageFormat::Tiff, encoded(image::ImageFormat::Tiff)),
        ] {
            let (kept, png) = pasted_image(format, &bytes).expect("converted");
            assert_eq!(kept, ImageFormat::Png);
            let back = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
            assert_eq!((back.width(), back.height()), (2, 3));
        }
        // The four a brief takes are kept as they are.
        assert_eq!(
            pasted_image(ImageFormat::Jpeg, b"jpeg"),
            Some((ImageFormat::Jpeg, b"jpeg".to_vec()))
        );
        // What does not decode, and other kinds, are refused.
        assert_eq!(pasted_image(ImageFormat::Bmp, b"not a bmp"), None);
        assert_eq!(pasted_image(ImageFormat::Svg, b"<svg/>"), None);
    }

    #[test]
    fn pasted_name_numbers() {
        assert_eq!(pasted_name(1), "pasted-1.png");
        assert_eq!(pasted_name(12), "pasted-12.png");
    }

    #[test]
    fn review_choices_come_to_the_other_agent_the_tasks_or_the_named_one() {
        use agent_runtime::AgentKind;
        let claude = AgentKind::ClaudeCode;
        let codex = AgentKind::Codex;
        assert_eq!(review_kind(None, Some(&claude)), Some(codex.clone()));
        assert_eq!(review_kind(None, Some(&codex)), Some(claude.clone()));
        assert_eq!(review_kind(Some("same"), Some(&codex)), Some(codex.clone()));
        assert_eq!(review_kind(Some("pi"), Some(&claude)), Some(AgentKind::Pi));
        // No default agent: nothing to resolve "other" or "same" to.
        assert_eq!(review_kind(None, None), None);
        assert_eq!(review_kind(Some("same"), None), None);
    }

    #[test]
    fn the_projects_box_names_two_and_counts_the_rest() {
        let v = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(projects_summary(&[]), "Pick a project");
        assert_eq!(projects_summary(&v(&["app"])), "app");
        assert_eq!(projects_summary(&v(&["app", "api"])), "app, api");
        assert_eq!(projects_summary(&v(&["app", "api", "web", "docs"])), "app, api + 2 more");
    }
    use crate::theme::HarnessTheme;

    #[test]
    fn project_names_stay_readable_and_ticked_ones_are_brighter() {
        let hx = HarnessTheme::dark_colors();
        assert_eq!(project_name_color(true, &hx), hx.tx0);
        assert_eq!(project_name_color(false, &hx), hx.tx1);
    }
}
