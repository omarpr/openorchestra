//! Centered "New task" dialog — name, brief, optional branch, project members —
//! and its single-project "New worktree" mode, opened from a PROJECTS row.

use super::super::*;
use super::{modal_button, modal_control, toggled};
use crate::workspace::factory::{NewTaskPrimary, NewTaskStep, new_task_primary, shown_new_task_step};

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
        let name_error = dialog.name_required.then_some("Enter a name.");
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

        let field_label = |label: &str| {
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx2)
                .child(label.to_string())
        };

        let card = dialog.focus.card(div().id("new-task-card"), title);
        let card =
            card.w(px(DIALOG_W).min(window.viewport_size().width - px(24.0)))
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
                .child(self.render_new_task_workflows(hx, cx))
                .child(self.render_new_task_approvals(hx, cx))
                .when_some(factory_refusal, |d, refusal| d.child(refusal_note(refusal, hx)))
        } else {
            card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("Name"))
                            .child(dialog_input(task_input("Name", &dialog.name, false, name_error, hx, cx)))
                            .when_some(name_error, |d, error| {
                                d.child(
                                    div()
                                        .id("new-task-name-error")
                                        .role(gpui::Role::Alert)
                                        .aria_label(error)
                                        .text_xs()
                                        .text_color(hx.red)
                                        .child(error),
                                )
                            }),
                    )
                    .children(self.render_new_task_ticket(hx, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            // A factory run needs its request in the brief.
                            .child(field_label(if is_worktree && !(factory_offered && factory_on) {
                                "Brief (optional)"
                            } else {
                                "Brief"
                            }))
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
                            })
                            .child(div().text_xs().text_color(hx.tx2).child(
                                if is_worktree {
                                    "Given to the agent as its starting prompt."
                                } else {
                                    "Shared with every agent as the starting prompt."
                                },
                            )),
                    )
                    .when(factory_offered, |d| {
                        d.child(render_factory_checkbox(factory_on, hx, cx))
                    })
                    .when_some(factory_refusal.clone(), |d, refusal| {
                        // Under "Run as factory": px_1 + the 16px box + gap_2.
                        d.child(refusal_note(refusal, hx).pl(px(28.0)))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("Branch"))
                            .child(dialog_input(task_input("Branch", &dialog.branch, false, None, hx, cx)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(hx.tx2)
                                    .child("Leave empty to use the placeholder name."),
                            ),
                    )
                    .child(match &worktree_for {
                        // One project, fixed by where `+` was clicked: shown, not picked.
                        Some(repo) => div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label("Project"))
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
                            .min_h_0()
                            .child(field_label("Projects"))
                            .child(
                                div()
                                    .id("new-task-projects")
                                    .flex()
                                    .flex_col()
                                    .flex_shrink_0()
                                    .h(px(project_list_height(self.data.repos.len())))
                                    .overflow_y_scroll()
                                    .p_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(hx.border)
                                    .child(self.render_new_task_members(hx, cx)),
                            ),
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
                "Creates a git worktree of this project on its own branch, with an agent and the project's setup scripts. It is listed under the project and under TASKS."
            } else {
                "Name labels the effort. Brief is the starting prompt injected into agents. Multi-project tasks get a coordinator agent that delegates to each project's agent over A2A — project AGENTS.md is never overwritten."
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

    /// The workflow step's "Workflow" picker: one row per listed workflow,
    /// the chosen one ticked, in the project list's row style.
    fn render_new_task_workflows(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let chosen = self.new_task_workflow().map(|w| w.name.clone());
        // The chosen workflow's permission level, and what Unattended means.
        let permissions = self.new_task_workflow().map(|bp| {
            let warning = crate::workspace::workflow_edit::permissions_warning(bp.permissions);
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .px_2()
                .text_xs()
                .text_color(hx.tx2)
                .child(format!(
                    "Permissions: {}",
                    crate::workspace::factory_board::permissions_label(bp.permissions)
                ))
                .children(warning.map(|w| div().text_color(hx.amber).child(w)))
        });
        let mut list = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(hx.border);
        for (i, workflow) in self.factory.workflows.iter().enumerate() {
            let name = workflow.name.clone();
            let on = chosen.as_ref() == Some(&name);
            let pick = name.clone();
            list = list.child(
                modal_control(
                    ("new-task-workflow", i),
                    format!("Workflow: {name}"),
                    gpui::Role::RadioButton,
                    hx,
                )
                .aria_toggled(toggled(on))
                .flex()
                .items_center()
                .gap_2()
                .h(px(32.0))
                .px_2()
                .cursor_pointer()
                .when(on, |d| d.bg(tint(hx.accent, 0.10)))
                .hover(|d| d.bg(hx.surface_hover))
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.pick_new_task_workflow(&pick, cx);
                }))
                .child(checkbox_box(on, hx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(project_name_color(on, hx))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(name),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child("Workflow"),
            )
            .child(list)
            .children(permissions)
            .children(self.render_new_task_review_agent(hx, cx))
    }

    /// "Linear ticket", while signed in to Linear: the picked ticket with
    /// ✕, else a search box and the tickets it found (the factory label's
    /// when it is empty).
    fn render_new_task_ticket(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.linear.signed_in != Some(true) {
            return None;
        }
        let dialog = self.new_task.as_ref()?;
        let label = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child("Linear ticket"),
            )
            .when(self.linear.loading, |d| d.child(div().text_xs().text_color(hx.tx2).child("…")));
        let mut col = div().flex().flex_col().gap_1().child(label);
        if let Some(picked) = &dialog.picked {
            let t = &picked.ticket;
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(hx.border)
                    .child(div().text_xs().font_family(hx.font_mono).text_color(hx.accent).child(t.identifier.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(hx.tx0)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(t.title.clone()),
                    )
                    .child(
                        modal_button("new-task-ticket-drop", format!("Drop {}", t.identifier), hx)
                            .child("✕")
                            .on_click(cx.listener(|ws, _, window, cx| {
                                cx.stop_propagation();
                                ws.linear_drop_pick(window, cx);
                            })),
                    ),
            );
            return Some(col.into_any_element());
        }
        col = col.child(dialog_input(task_input("Linear ticket", &dialog.ticket_query, false, None, hx, cx)));
        let mut list = div().flex().flex_col().gap_0p5();
        for (i, t) in self.linear.results.iter().take(8).enumerate() {
            let pick = t.identifier.clone();
            let labels = t.labels.join(", ");
            list = list.child(
                modal_control(
                    ("new-task-ticket", i),
                    format!("Ticket {}: {}", t.identifier, t.title),
                    gpui::Role::Button,
                    hx,
                )
                .flex()
                .items_center()
                .gap_2()
                .h(px(28.0))
                .px_2()
                .cursor_pointer()
                .hover(|d| d.bg(hx.surface_hover))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    ws.linear_pick(pick.clone(), window, cx);
                }))
                .child(div().flex_none().text_xs().font_family(hx.font_mono).text_color(hx.tx1).child(t.identifier.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(hx.tx0)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(t.title.clone()),
                )
                .child(div().flex_none().text_xs().text_color(hx.tx2).child(labels)),
            );
        }
        col = col.child(list);
        if let Some(note) = &self.linear.note {
            col = col.child(div().text_xs().text_color(hx.tx2).child(note.clone()));
        }
        Some(col.into_any_element())
    }

    /// "Review agent", for a workflow with a review stage: who runs it.
    fn render_new_task_review_agent(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::workspace::factory::{agent_on_path, has_review_stage, review_agent_options};
        if !self.new_task_workflow().is_some_and(has_review_stage) {
            return None;
        }
        let chosen = self.new_task.as_ref()?.review_agent.clone();
        let installed: Vec<AgentKind> = AgentKind::known().into_iter().filter(agent_on_path).collect();
        let mut list = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(hx.border);
        for (i, (choice, label)) in review_agent_options(&installed).into_iter().enumerate() {
            let on = choice == chosen;
            list = list.child(
                modal_control(
                    ("new-task-review-agent", i),
                    format!("Review agent: {label}"),
                    gpui::Role::RadioButton,
                    hx,
                )
                .aria_toggled(toggled(on))
                .flex()
                .items_center()
                .gap_2()
                .h(px(28.0))
                .px_2()
                .cursor_pointer()
                .when(on, |d| d.bg(tint(hx.accent, 0.10)))
                .hover(|d| d.bg(hx.surface_hover))
                .on_click(cx.listener(move |ws, _, _, cx| {
                    cx.stop_propagation();
                    ws.pick_new_task_review_agent(choice.clone(), cx);
                }))
                .child(checkbox_box(on, hx))
                .child(div().text_sm().text_color(project_name_color(on, hx)).child(label)),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .mt_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(hx.tx2)
                        .child("Review agent"),
                )
                .child(list)
                .into_any_element(),
        )
    }

    /// The workflow step's row per stage: the stage's name, then its "Ask me
    /// before moving on" tick. A split stage's (the plan's) is checked and
    /// disabled: the plan always waits for the owner.
    fn render_new_task_approvals(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bp = self.new_task_workflow();
        let rows = bp
            .map(crate::workspace::factory::approval_rows)
            .unwrap_or_default();
        let marks = self.new_task.as_ref().map(|d| &d.approvals);
        let mut col = div().flex().flex_col().gap_0p5();
        for (i, (stage, _)) in rows.into_iter().enumerate() {
            let locked = bp.is_some_and(|bp| crate::workspace::factory::approval_locked(bp, &stage));
            let on = locked || marks.and_then(|m| m.get(&stage)).copied().unwrap_or(false);
            let name = stage.clone();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .h(px(32.0))
                    .px_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(hx.tx1)
                            .child(stage.clone()),
                    )
                    .child(
                        modal_control(
                            ("new-task-approval", i),
                            format!("Ask me before moving on: {stage}"),
                            gpui::Role::CheckBox,
                            hx,
                        )
                        .aria_toggled(toggled(on))
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap_2()
                        .when(locked, |d| {
                            d.opacity(0.6)
                                .tooltip(tip("The plan always waits for your approval"))
                        })
                        .when(!locked, |d| {
                            d.cursor_pointer().on_click(cx.listener(move |ws, _, _, cx| {
                                cx.stop_propagation();
                                ws.toggle_new_task_approval(&name, cx);
                            }))
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(hx.tx1)
                                .child("Ask me before moving on"),
                        )
                        .child(checkbox_box(on, hx)),
                    ),
            );
        }
        col
    }

    fn render_new_task_members(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // One row per project, previewing the post-create member list: checkbox
        // for include, and a Home radio only while a single project is in. With
        // two or more the task's coordinator leads and every repo is a peer, so
        // there is no home to pick (the first checked one is recorded).
        let multi = self.new_task_repos.len() >= 2;
        let mut col = div().flex().flex_col().gap_0p5();
        for (i, repo) in self.data.repos.iter().enumerate() {
            let name = repo.name.clone();
            let included = self.new_task_repos.iter().any(|n| n == &name);
            let is_home = included && !multi && self.new_task_home == name;
            let label = repo.name.clone();
            let name_for_check = name.clone();
            let name_for_home = name.clone();

            // The whole row is the checkbox: one tab stop, one click target.
            let mut row = modal_control(
                ("new-task-check", i),
                label.clone(),
                gpui::Role::CheckBox,
                hx,
            )
            .aria_toggled(toggled(included))
            .flex()
            .items_center()
            .gap_2()
            .h(px(32.0))
            .px_2()
            .cursor_pointer()
            .when(included, |d| d.bg(tint(hx.accent, 0.10)))
            .hover(|d| d.bg(hx.surface_hover))
            .on_click(cx.listener(move |ws, _, _, cx| {
                cx.stop_propagation();
                ws.toggle_new_task_repo(&name_for_check, cx);
            }))
            .child(checkbox_box(included, hx));

            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(project_name_color(included, hx))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(label),
            );

            if included && !multi {
                let radio = if is_home { "●" } else { "○" };
                row = row.child(
                    modal_control(
                        ("new-task-home", i),
                        format!("{} as home project", name),
                        gpui::Role::RadioButton,
                        hx,
                    )
                    .aria_toggled(toggled(is_home))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if is_home { hx.accent } else { hx.tx2 })
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.set_new_task_home(&name_for_home, cx);
                    }))
                    .child(radio)
                    .child(
                        div()
                            .text_xs()
                            .text_color(if is_home { hx.accent } else { hx.tx2 })
                            .child("Home"),
                    ),
                );
            }

            col = col.child(row);
        }
        col
    }
}

/// "Run as factory": the quit prompt's checkbox look, in the modal's tab
/// order like the project checkboxes, with what a run does underneath.
fn render_factory_checkbox(
    on: bool,
    hx: &HarnessTheme,
    cx: &mut Context<HarnessWorkspace>,
) -> impl IntoElement {
    modal_control(
        "new-task-factory",
        "Run as factory",
        gpui::Role::CheckBox,
        hx,
    )
    .aria_toggled(toggled(on))
    .flex()
    .items_start()
    .gap_2()
    .px_1()
    .py_0p5()
    .cursor_pointer()
    .on_click(cx.listener(|ws, _, _, cx| {
        cx.stop_propagation();
        ws.toggle_new_task_factory(cx);
    }))
    .child(checkbox_box(on, hx).mt(px(1.0)))
    .child(
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(div().text_sm().text_color(hx.tx1).child("Run as factory"))
            .child(
                div()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child("Triage, implement and open a draft PR on its own, in fresh agent tabs."),
            ),
    )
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

/// Height of the New Task dialog's project list: up to four 32 px rows
/// (2 px apart, in `p_1` padding and a 1 px border); more scroll.
fn project_list_height(projects: usize) -> f32 {
    let rows = projects.clamp(1, 4) as f32;
    rows * 32.0 + (rows - 1.0) * 2.0 + 2.0 * 4.0 + 2.0 * 1.0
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

#[cfg(test)]
mod tests {
    use super::{
        BriefPaste, MAX_BRIEF_IMAGES, MAX_IMAGE_BYTES, accept_image, accept_image_count,
        brief_paste, pasted_image, pasted_name, project_list_height, project_name_color,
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
    fn the_project_list_shows_up_to_four_rows_and_scrolls_past_them() {
        // Rows are 32 px with 2 px between, inside 4 px padding and a 1 px border.
        assert_eq!(project_list_height(1), 32.0 + 10.0);
        assert_eq!(project_list_height(4), 4.0 * 32.0 + 3.0 * 2.0 + 10.0);
        assert_eq!(project_list_height(12), project_list_height(4));
        assert_eq!(project_list_height(0), project_list_height(1));
    }
    use crate::theme::HarnessTheme;

    #[test]
    fn project_names_stay_readable_and_ticked_ones_are_brighter() {
        let hx = HarnessTheme::dark_colors();
        assert_eq!(project_name_color(true, &hx), hx.tx0);
        assert_eq!(project_name_color(false, &hx), hx.tx1);
    }
}
