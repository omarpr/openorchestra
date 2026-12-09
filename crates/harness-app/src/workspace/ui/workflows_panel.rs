//! The Workflows page's details panel, under the graph: the selected stage's settings, or the
//! workflow's own, editable on your workflow (text boxes and dropdowns
//! that change it through `workflow_edit`) and values only elsewhere.

use ::factory::edit::Worker;
use ::factory::{Blueprint, ForemanJob};

use super::super::*;
use super::factory_view::{fv_button, set_editor_text};
use super::new_task::{checkbox_box, task_input};
use super::workflows_view::{EntryKind, Selection, WorkflowsView};
use crate::workspace::workflow_edit::{
    AGENT_CHOICES, EditOp, JOB_CHOICES, Side, TextField, Typed, agent_label, boxes, effort_choices,
    effort_label, job_label, model_choices, model_cli, model_label, one_line, permissions_warning,
    split_choices, split_label, takes_lines, typed, PERMISSION_CHOICES,
};
use crate::review_overview::ReviewCli;
use crate::review_overview::models::ModelCatalog;
use crate::workspace::factory_board::permissions_label;

/// The header's and details panel's text boxes for one of your workflows,
/// made afresh from the workflow whenever the selection changes or a click
/// changes it, and never while you type: typing changes the workflow
/// through them, never the other way round.
pub(super) struct Panel {
    /// The stage the boxes are for; `None` for the workflow itself.
    pub(super) stage: Option<String>,
    /// Each box, with the text it holds as far as the workflow knows: as
    /// it was filled, then as last typed. An edit event whose text equals
    /// it (the filling itself) changes nothing.
    pub(super) editors: Vec<(TextField, Entity<Editor>, String)>,
    /// Why the stage name typed was not taken (the stage keeps its name).
    pub(super) stage_name_error: Option<String>,
    /// Why the max rounds typed was not taken.
    pub(super) rounds_error: Option<String>,
    pub(super) _subs: Vec<gpui::Subscription>,
}

impl Panel {
    pub(super) fn editor(&self, field: TextField) -> Option<&Entity<Editor>> {
        self.editors.iter().find(|(f, ..)| *f == field).map(|(_, e, _)| e)
    }

    /// The text box `field` holds, as far as the workflow knows.
    fn held(&mut self, field: TextField) -> Option<&mut String> {
        self.editors.iter_mut().find(|(f, ..)| *f == field).map(|(.., t)| t)
    }
}

/// One choice of a panel dropdown: its label, whether it is the value now,
/// and what picking it does.
struct Choice {
    label: String,
    current: bool,
    action: ChoiceAction,
}

enum ChoiceAction {
    /// Change the workflow.
    Edit(EditOp),
    /// Ask the CLI for its models again (the Model dropdown's last row).
    ReloadModels(ReviewCli),
}

impl HarnessWorkspace {
    /// Make the header's and details panel's text boxes afresh from the
    /// workflow being edited and the selection; none for a workflow that
    /// is not yours.
    pub(super) fn workflows_build_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_mut() else {
            return;
        };
        view.panel = None;
        let Some(edit) = view.editing.as_ref() else {
            return;
        };
        let stage = match &view.selected {
            Selection::Stage(s) if edit.bp.stage(s).is_some() => Some(s.clone()),
            _ => None,
        };
        let boxes = boxes(&edit.bp, stage.as_deref());
        let mut editors = Vec::with_capacity(boxes.len());
        let mut subs = Vec::with_capacity(boxes.len());
        let mono = crate::theme::theme(cx).font_mono;
        let viewport_h = f32::from(window.viewport_size().height);
        for (field, text) in boxes {
            let placeholder = box_placeholder(field);
            let editor = cx.new(|cx| {
                let mut e = match box_lines(field, viewport_h) {
                    Some((min, max)) => Editor::auto_height(min, max, window, cx),
                    None => Editor::single_line(window, cx),
                };
                // The editor draws in its own font, not its box's.
                match field {
                    TextField::Prompt => e.set_text_style_refinement(gpui::TextStyleRefinement {
                        font_family: Some(mono.into()),
                        ..Default::default()
                    }),
                    TextField::HeaderName => e.set_text_style_refinement(gpui::TextStyleRefinement {
                        font_size: Some(gpui::rems(1.0).into()),
                        ..Default::default()
                    }),
                    _ => {}
                }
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
            // As the editor holds it (it may tidy line endings), so its own
            // filling reads as no change.
            let held = editor.read(cx).text(cx);
            editors.push((field, editor, held));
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
        let typed_in = editor.read(cx).text(cx);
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
        let Some(bp) = view.editing.as_ref().map(|e| &e.bp) else {
            return;
        };
        let stage = panel.stage.clone();
        let before = panel.held(field).map(|t| t.clone()).unwrap_or_default();
        // The filling itself, as the box was filled (a hand-written value
        // may hold a line break).
        if typed_in == before {
            return;
        }
        // A one-line box takes no line breaks, pasted ones included.
        let text = one_line(field, &typed_in);
        if text != typed_in {
            set_editor_text(editor, &text, cx);
        }
        let result = typed(bp, field, stage.as_deref(), &before, &text);
        if result == Typed::Unchanged {
            return;
        }
        if let Some(held) = panel.held(field) {
            *held = text.clone();
        }
        let error = match field {
            TextField::StageName => Some(&mut panel.stage_name_error),
            TextField::MaxRounds => Some(&mut panel.rounds_error),
            _ => None,
        };
        let op = match result {
            Typed::Unchanged => return,
            Typed::Refused(why) => {
                if let Some(error) = error {
                    *error = Some(why);
                }
                cx.notify();
                return;
            }
            Typed::Change(op) => {
                if let Some(error) = error {
                    *error = None;
                }
                op
            }
        };
        match &op {
            EditOp::Name(name) => {
                // The other name box shows the same name, and knows it.
                let other = if field == TextField::Name {
                    TextField::HeaderName
                } else {
                    TextField::Name
                };
                if let Some(other_editor) = panel.editor(other).cloned()
                    && other_editor.read(cx).text(cx) != *name
                {
                    if let Some(held) = panel.held(other) {
                        *held = name.clone();
                    }
                    set_editor_text(&other_editor, name, cx);
                }
            }
            EditOp::RenameStage { to, .. } => {
                panel.stage = Some(to.clone());
                view.selected = Selection::Stage(to.clone());
            }
            _ => {}
        }
        cx.notify();
        self.workflows_edit(op, cx);
    }

    /// The details panel: the selected stage's settings, or the workflow's
    /// own (its name and start stage), in labelled sections. Editable on
    /// your workflow; values only on a built-in.
    pub(super) fn render_workflow_panel(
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
        let mut col = div().flex().flex_col().gap(px(SECTION_GAP)).p_4();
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
            let permissions = Choice::list(PERMISSION_CHOICES.map(|p| {
                (permissions_label(p).to_string(), p == bp.permissions, EditOp::SetPermissions(p))
            }));
            return col
                .child(
                    panel_section("Basics", true, hx)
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
                        .child(panel_row(
                            "Permissions",
                            self.panel_picker(
                                view,
                                panel.is_some(),
                                "permissions",
                                permissions_label(bp.permissions).into(),
                                permissions,
                                hx,
                                cx,
                            ),
                            hx,
                        ))
                        .children(permissions_warning(bp.permissions).map(|warning| {
                            div().text_xs().text_color(hx.amber).child(warning)
                        })),
                )
                .into_any_element();
        };
        let editable = panel.is_some();
        let foreman = bp.is_foreman(st);
        let name = st.name.clone();
        let error = panel.and_then(|p| p.stage_name_error.clone());
        let worker = Choice::list([
            ("Agent".to_string(), !foreman, EditOp::Worker { stage: name.clone(), worker: Worker::Agent }),
            ("App".to_string(), foreman, EditOp::Worker { stage: name.clone(), worker: Worker::App }),
        ]);
        let worker_label = if foreman { "App" } else { "Agent" };
        col = col.child(
            panel_section("Basics", true, hx)
                .child(panel_row(
                    "Name",
                    self.panel_text_box(panel, TextField::StageName, "Stage name", name.clone(), error, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Worker",
                    self.panel_picker(view, editable, "worker", worker_label.into(), worker, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "About",
                    self.panel_text_box(panel, TextField::About, "About", st.about.clone().unwrap_or_default(), None, hx, cx),
                    hx,
                )),
        );
        let mut work = if foreman {
            let job = st.does.unwrap_or(ForemanJob::Deliver);
            let jobs = Choice::list(JOB_CHOICES.map(|j| {
                (job_label(j).to_string(), j == job, EditOp::Job { stage: name.clone(), job: j })
            }));
            panel_section("Job", false, hx).child(panel_row(
                "Job",
                self.panel_picker(view, editable, "job", job_label(job).into(), jobs, hx, cx),
                hx,
            ))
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
            let splits = Choice::list(split_choices(bp, &name).into_iter().map(|(t, on)| {
                (split_label(t.as_deref()), on, EditOp::Split { stage: name.clone(), target: t })
            }));
            panel_section("Agent", false, hx)
                .child(panel_row(
                    "Agent",
                    self.panel_picker(view, editable, "agent", agent_label(st.agent.as_deref()), agent_choices, hx, cx),
                    hx,
                ))
                .child(panel_row(
                    "Model",
                    self.panel_model_picker(view, editable, st, hx, cx),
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
                ))
                // After its approval, the stage's `items` become runs that
                // start here.
                .child(panel_row(
                    "Split into items starting at",
                    self.panel_picker(view, editable, "split", split_label(st.split.as_deref()), splits, hx, cx),
                    hx,
                ))
        };
        // Approval, on either worker.
        let on = st.approval;
        let approval_stage = name.clone();
        work = work.child(
            div()
                .id("workflows-approval")
                .role(gpui::Role::CheckBox)
                .aria_label("Ask me before moving on")
                .aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
                .flex()
                .items_center()
                .gap_2()
                .h(px(INPUT_H))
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
        col = col.child(work);
        for (side, list, label) in [(Side::Inputs, &st.inputs, "Inputs"), (Side::Outputs, &st.outputs, "Outputs")] {
            col = col.child(panel_section(label, false, hx).child(self.panel_fields(panel, &name, side, list, hx, cx)));
        }
        if !foreman {
            col = col.child(panel_section("Prompt", false, hx).child(self.panel_text_box(
                panel,
                TextField::Prompt,
                "Prompt",
                st.prompt.clone(),
                None,
                hx,
                cx,
            )));
        }
        col = col.child(panel_section("Routes", false, hx).child(self.panel_routes(view, panel, bp, st, hx, cx)));
        if editable {
            let stage = name.clone();
            col = col.child(
                div().pt(px(SECTION_GAP)).border_t_1().border_color(hx.border).child(
                    panel_button(fv_button("workflows-delete-stage", "Delete stage", false, true, hx))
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

    /// Stage `st`'s model, picked from its agent's models (the same catalog
    /// the Review settings list), with what the list is waiting on under it.
    fn panel_model_picker(
        &self,
        view: &WorkflowsView,
        editable: bool,
        st: &::factory::Stage,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cli = model_cli(st.agent.as_deref());
        let catalog = cli.and_then(|c| self.review_model_catalogs.get(&c));
        let models = match catalog {
            Some(ModelCatalog::Ready(models)) => models.as_slice(),
            _ => &[],
        };
        let stage = st.name.clone();
        let mut choices = Choice::list(model_choices(st, models).into_iter().map(|(label, model)| {
            let current = model == st.model;
            (label, current, EditOp::Model { stage: stage.clone(), model })
        }));
        if let Some(cli) = cli {
            choices.push(Choice {
                label: "Reload models".into(),
                current: false,
                action: ChoiceAction::ReloadModels(cli),
            });
        }
        let note = match (cli, catalog) {
            (Some(_), Some(ModelCatalog::Loading)) => Some("Loading models…".to_string()),
            (Some(_), Some(ModelCatalog::Failed(why))) => Some(why.clone()),
            (Some(_), _) => None,
            (None, _) if st.agent.is_none() => {
                Some("Pick an agent to choose from its models.".to_string())
            }
            (None, _) => Some("This agent is launched without a model.".to_string()),
        };
        let picker = self.panel_picker(
            view,
            editable,
            MODEL_PICKER,
            model_label(st.model.as_deref()),
            choices,
            hx,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .child(picker)
            .children(
                note.filter(|_| editable)
                    .map(|n| div().text_xs().text_color(hx.tx2).child(n)),
            )
            .into_any_element()
    }

    /// The Model dropdown opened: its agent's models from the last catalog
    /// stored, else asked of the CLI (opening the list is asking for them).
    fn workflows_models_opened(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.workflows_view.as_ref() else {
            return;
        };
        let agent = match (&view.selected, view.editing.as_ref()) {
            (Selection::Stage(s), Some(e)) => e.bp.stage(s).and_then(|st| st.agent.clone()),
            _ => return,
        };
        let Some(cli) = model_cli(agent.as_deref()) else {
            return;
        };
        match self.review_model_catalogs.get(&cli) {
            Some(ModelCatalog::Ready(_) | ModelCatalog::Loading) => return,
            Some(ModelCatalog::Failed(_)) => {
                self.load_review_model_catalog(cli, cx);
                return;
            }
            None => {}
        }
        match crate::review_overview::models::read_cache(&self.state_dir, cli) {
            Some(models) => {
                self.review_model_catalogs
                    .insert(cli, ModelCatalog::Ready(models));
            }
            None => self.load_review_model_catalog(cli, cx),
        }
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
            Some(editor) => panel_input(label, editor, field, error.as_deref(), hx, cx).into_any_element(),
            None if field == TextField::Prompt => panel_value(value, hx).font_family(hx.font_mono).into_any_element(),
            None => panel_value(value, hx).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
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
            return panel_value(value, hx).into_any_element();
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
            .h(px(INPUT_H))
            .px(px(INPUT_PX))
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
                    let opening = view.picker_open.as_deref() != Some(key.as_str());
                    view.picker_open = opening.then(|| key.clone());
                    if opening && key == MODEL_PICKER {
                        ws.workflows_models_opened(cx);
                    }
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
            let (action, current) = (choice.action, choice.current);
            div()
                .id(gpui::SharedString::from(format!("workflows-picker-{id}-{i}")))
                .role(gpui::Role::MenuItem)
                .aria_label(choice.label.clone())
                .aria_selected(choice.current)
                .flex()
                .items_center()
                .h(px(30.0))
                .px_2()
                .rounded_md()
                .text_sm()
                .text_color(if choice.current { hx.accent } else { hx.tx0 })
                .cursor_pointer()
                .hover(|d| d.bg(tint(hx.tx0, 0.08)))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    match &action {
                        // The value already: only the list closes.
                        ChoiceAction::Edit(_) if current => {
                            if let Some(view) = ws.workflows_view.as_mut() {
                                view.picker_open = None;
                            }
                            cx.notify();
                        }
                        ChoiceAction::Edit(op) => ws.workflows_click(op.clone(), window, cx),
                        // The list stays open, to fill in as the models come.
                        ChoiceAction::ReloadModels(cli) => ws.load_review_model_catalog(*cli, cx),
                    }
                }))
                .child(choice.label)
        });
        let list = div()
            .id(gpui::SharedString::from(format!("workflows-picker-{id}-list")))
            .min_w(px(200.0))
            .max_h(px(320.0))
            .overflow_y_scroll()
            // The page under the open list would scroll with it (gpui
            // scrolls every box under the pointer): keep the wheel here.
            .on_scroll(|_, _, cx| cx.stop_propagation())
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
        col = col.child(crate::workspace::dropdown(list, crate::workspace::DropAlign::Left));
        col.into_any_element()
    }

    /// A stage's inputs or outputs: per row, a name on one line and its
    /// description in a box under it, with remove and add on your workflow.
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
                .gap_1()
                .w_full();
            let Some(p) = panel else {
                return row
                    .child(div().text_sm().font_family(hx.font_mono).text_color(hx.tx0).child(f.name.clone()))
                    .child(div().text_sm().text_color(hx.tx1).child(f.description.clone()))
                    .into_any_element();
            };
            let remove = stage.to_string();
            row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .children(p.editor(TextField::FieldName(side, i)).map(|e| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(panel_input("Field name", e, TextField::FieldName(side, i), None, hx, cx))
                    }))
                    .child(
                        square_button(fv_button(format!("workflows-{tag}-{i}-remove"), "×", false, true, hx))
                            .aria_label(format!("Remove the {tag} ‘{}’", f.name))
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                let op = EditOp::RemoveField { stage: remove.clone(), side, index: i };
                                ws.workflows_click(op, window, cx)
                            })),
                    ),
            )
            .children(
                p.editor(TextField::FieldDescription(side, i))
                    .map(|e| panel_input("Field description", e, TextField::FieldDescription(side, i), None, hx, cx)),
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
            .gap(px(ROW_GAP))
            .w_full()
            .when(list.is_empty() && panel.is_none(), |d| d.child(panel_value(String::new(), hx)))
            .children(rows)
            .when(panel.is_some(), |d| {
                d.child(
                    div().flex().child(
                        panel_button(fv_button(format!("workflows-add-{tag}"), label, false, true, hx)).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.workflows_click(EditOp::AddField { stage: add.clone(), side }, window, cx)
                            }),
                        ),
                    ),
                )
            })
            .into_any_element()
    }

    /// A stage's routes, a card each: the stage it goes to, then when;
    /// Watch CI's conditions are fixed (`green`, `red`), so only their
    /// targets change.
    fn panel_routes(
        &self,
        view: &WorkflowsView,
        panel: Option<&Panel>,
        bp: &Blueprint,
        st: &::factory::Stage,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fixed = ::factory::edit::routes_fixed(bp, st);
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
                Some(editor) if !fixed => {
                    panel_input("Condition", editor, TextField::RouteWhen(i), None, hx, cx).into_any_element()
                }
                _ => panel_value(r.when.clone().unwrap_or_else(|| "always".into()), hx).into_any_element(),
            };
            let remove = st.name.clone();
            div()
                .id(gpui::SharedString::from(format!("workflows-route-{i}")))
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .p(px(10.0))
                .rounded_md()
                .border_1()
                .border_color(hx.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(field_label("To", hx))
                        .when(editable && !fixed, |d| {
                            d.child(
                                fv_button(format!("workflows-route-{i}-remove"), "×", false, true, hx)
                                    .aria_label(format!("Remove the route to {}", r.stage))
                                    .text_sm()
                                    .on_click(cx.listener(move |ws, _, window, cx| {
                                        let op = EditOp::RemoveRoute { stage: remove.clone(), index: i };
                                        ws.workflows_click(op, window, cx)
                                    })),
                            )
                        }),
                )
                .child(target)
                .child(div().pt_1().child(field_label("When", hx)))
                .child(when)
        });
        let add = st.name.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(ROW_GAP))
            .w_full()
            .children(rows)
            .when(editable && !fixed, |d| {
                d.child(
                    div().flex().child(
                        panel_button(fv_button("workflows-add-route", "+ Route", false, true, hx)).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.workflows_click(EditOp::AddRoute { stage: add.clone() }, window, cx)
                            }),
                        ),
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
            .map(|(label, current, op)| Choice {
                label,
                current,
                action: ChoiceAction::Edit(op),
            })
            .collect()
    }
}

/// The Model dropdown's id, which loads its models as it opens.
const MODEL_PICKER: &str = "model";

/// The height of the details panel's one-line boxes and dropdowns.
const INPUT_H: f32 = 32.0;
/// The room either side of the text in a box.
const INPUT_PX: f32 = 9.0;
/// The space between the settings of a section.
const FIELD_GAP: f32 = 14.0;
/// The space either side of the line between two sections.
const SECTION_GAP: f32 = 20.0;
/// The space between the rows of a list (inputs, outputs, routes).
const ROW_GAP: f32 = 10.0;
/// The tallest a box of several lines grows before it scrolls; its
/// editor's own line count decides the height below that.
const MULTI_MAX_H: f32 = 1600.0;

/// A labelled group of the details panel's settings; a thin line over each
/// but the first.
fn panel_section(title: &'static str, first: bool, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(FIELD_GAP))
        .w_full()
        .when(!first, |d| d.pt(px(SECTION_GAP)).border_t_1().border_color(hx.border))
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx0)
                .child(title),
        )
}

/// A setting's label: small, semibold, muted.
fn field_label(label: &'static str, hx: &HarnessTheme) -> gpui::Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(hx.tx2)
        .child(label)
}

/// A setting of the details panel: its label over its control.
fn panel_row(label: &'static str, control: AnyElement, hx: &HarnessTheme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .child(field_label(label, hx))
        .child(control)
}

/// A setting's value where it cannot be changed (`—` when unset).
fn panel_value(value: String, hx: &HarnessTheme) -> gpui::Div {
    let empty = value.trim().is_empty();
    div()
        .text_sm()
        .text_color(if empty { hx.tx2 } else { hx.tx0 })
        .child(if empty { "—".to_string() } else { value })
}

/// Box `field` at the details panel's size: one line [`INPUT_H`] tall, or as
/// many lines as its editor shows ([`box_lines`]). A field's description
/// wraps over two lines but still holds one (`takes_lines`).
fn panel_input(
    label: &'static str,
    editor: &Entity<Editor>,
    field: TextField,
    error: Option<&str>,
    hx: &HarnessTheme,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let wraps = box_lines(field, 0.0).is_some();
    let input = task_input(label, editor, wraps, error, hx, cx).px(px(INPUT_PX));
    if !wraps {
        return input.h(px(INPUT_H));
    }
    let input = input.min_h(px(0.0)).max_h(px(MULTI_MAX_H)).py(px(6.0));
    if takes_lines(field) {
        return input;
    }
    // One line that wraps, so keys act as in a one-line box: Tab and
    // Shift-Tab move to the next and previous box instead of indenting, and
    // a new line is never typed (to be stripped again).
    input
        .role(gpui::Role::TextInput)
        .capture_action(|_: &editor::actions::Tab, window, cx| {
            cx.stop_propagation();
            window.focus_next(cx);
        })
        .capture_action(|_: &editor::actions::Backtab, window, cx| {
            cx.stop_propagation();
            window.focus_prev(cx);
        })
        .capture_action(|_: &editor::actions::Newline, _, cx| cx.stop_propagation())
        .capture_action(|_: &editor::actions::NewlineAbove, _, cx| cx.stop_propagation())
        .capture_action(|_: &editor::actions::NewlineBelow, _, cx| cx.stop_propagation())
}

/// One of the details panel's buttons (`+ Input`, `Delete stage`), at its
/// text size.
fn panel_button(button: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    button.flex().items_center().h(px(28.0)).px_2p5().text_sm()
}

/// A field row's `×`, as tall as the box beside it.
fn square_button(button: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    button
        .flex()
        .items_center()
        .justify_center()
        .size(px(INPUT_H))
        .p_0()
        .text_sm()
}

/// The lines box `field` shows (at least, at most) when it has several,
/// in a window `viewport_h` tall; `None` for a one-line box.
fn box_lines(field: TextField, viewport_h: f32) -> Option<(usize, usize)> {
    match field {
        TextField::About => Some((3, 8)),
        TextField::Prompt => Some((prompt_lines(viewport_h), 60)),
        TextField::FieldDescription(..) => Some((2, 6)),
        _ => None,
    }
}

/// The lines the Prompt box shows even empty: 12, and more in a tall
/// window (about a line per 24 px past 760), up to 30.
fn prompt_lines(viewport_h: f32) -> usize {
    ((viewport_h - 472.0) / 24.0).floor().clamp(12.0, 30.0) as usize
}

/// What box `field` says when empty.
fn box_placeholder(field: TextField) -> &'static str {
    match field {
        TextField::HeaderName | TextField::Name => "Workflow name",
        TextField::StageName => "stage_name",
        TextField::About => "What the stage does, for people",
        TextField::MaxRounds => "No cap",
        TextField::Prompt => "What the agent is asked to do",
        TextField::FieldName(..) => "name",
        TextField::FieldDescription(..) => "What it holds",
        TextField::RouteWhen(_) => "Always",
    }
}

#[cfg(test)]
mod tests {
    use super::{TextField, box_lines, prompt_lines};

    #[test]
    fn the_prompt_shows_twelve_lines_and_more_in_a_tall_window() {
        assert_eq!(prompt_lines(600.0), 12);
        assert_eq!(prompt_lines(760.0), 12);
        assert_eq!(prompt_lines(1000.0), 22);
        assert_eq!(prompt_lines(4000.0), 30);
    }

    #[test]
    fn descriptions_wrap_over_two_lines_and_names_hold_one() {
        use crate::workspace::workflow_edit::Side;
        assert_eq!(box_lines(TextField::FieldDescription(Side::Inputs, 0), 900.0), Some((2, 6)));
        assert_eq!(box_lines(TextField::FieldName(Side::Inputs, 0), 900.0), None);
        assert_eq!(box_lines(TextField::Prompt, 900.0).map(|(min, _)| min), Some(prompt_lines(900.0)));
    }
}
