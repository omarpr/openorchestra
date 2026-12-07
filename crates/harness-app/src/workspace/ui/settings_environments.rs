//! Settings > Environments: the machine built-in task environments run on
//! (task environments M5). Its fields, Save, Test connection and Remove
//! machine with its confirmation.
//!
//! Rendering only. The form's state and every action are in
//! `workspace/environments_machine.rs`.

use super::super::*;
use super::new_task::task_input;
use super::settings::section_title;
use crate::workspace::environments_machine::{Tone, machine_supported};
use task_env::Field;

/// Each field's label and the help beside it.
const FIELDS: [(Field, &str, &str); 6] = [
    (Field::Name, "Name", "shown in the app; the host when empty"),
    (Field::Host, "SSH host", "a host name or a Host from ~/.ssh/config"),
    (Field::User, "User", "optional"),
    (Field::Port, "Port", "optional"),
    (Field::Key, "Key file", "optional"),
    (Field::Folder, "Folder", "on the machine, under your home"),
];

impl HarnessWorkspace {
    /// The Environments pane of Settings.
    pub(crate) fn render_environments_settings(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let form = &self.machine_form;
        let supported = machine_supported();
        let mut col = div()
            .flex()
            .flex_col()
            .child(section_title("Machine", hx))
            .child(div().pb_2().text_xs().text_color(hx.tx1).child(
                "Run a task's environment on a machine you own. openOrchestra sends the \
                 project there over SSH and runs its compose file. You are asked before \
                 anything is sent.",
            ));
        if !supported {
            col = col.child(
                div()
                    .pb_2()
                    .text_sm()
                    .text_color(hx.amber)
                    .child("Environments need macOS or Linux"),
            );
        }
        if let Some(error) = &form.load_error {
            col = col.child(div().pb_2().text_xs().text_color(hx.red).child(format!(
                "{error}. Remove the machine to start again."
            )));
        }

        // ---- The fields -----------------------------------------------------
        if let Some(fields) = &form.fields {
            let mut rows = div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_2()
                // Enter in any field saves.
                .on_action(cx.listener(|ws, _: &menu::Confirm, _, cx| {
                    cx.stop_propagation();
                    ws.env_machine_save(cx);
                }));
            for ((field, editor), (_, label, help)) in fields.each().into_iter().zip(FIELDS) {
                let note = form.note(field);
                rows = rows.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .w(px(64.0))
                                .text_xs()
                                .text_color(hx.tx1)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(200.0))
                                .when(!supported, |d| d.opacity(0.5))
                                .child(task_input(label, editor, false, note, hx, cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child(help),
                        ),
                );
                if let Some(note) = note {
                    rows = rows.child(
                        div()
                            .pl(px(72.0))
                            .text_xs()
                            .text_color(hx.red)
                            .child(note.to_string()),
                    );
                }
            }
            col = col.child(rows);
        }

        // ---- Save, Test connection, Remove machine ------------------------
        let focus = &self.settings_focus;
        let button = |id: &'static str, label: &'static str, enabled: bool, cx: &mut Context<Self>| {
            focus
                .scroll_button(id, label, hx, cx)
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(hx.border)
                .bg(hx.surface)
                .text_xs()
                .text_color(hx.tx1)
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.bg(hx.surface_hover).text_color(hx.tx0))
                })
                .when(!enabled, |d| d.opacity(0.5))
                .child(label)
        };
        let can_save = supported && form.load_error.is_none();
        let can_test = supported && !form.testing;
        let can_remove = supported && (form.saved.is_some() || form.load_error.is_some());
        let mut buttons = div()
            .flex()
            .items_center()
            .gap_1p5()
            .pb_1()
            .child(
                button("env-machine-save", "Save", can_save, cx).when(can_save, |b| {
                    b.on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.env_machine_save(cx);
                    }))
                }),
            )
            .child(
                button("env-machine-test", "Test connection", can_test, cx).when(can_test, |b| {
                    b.on_click(cx.listener(|ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.env_machine_test(cx);
                    }))
                }),
            );
        if can_remove || (!supported && form.saved.is_some()) {
            buttons = buttons.child(
                button("env-machine-remove", "Remove machine", can_remove, cx).when(
                    can_remove,
                    |b| {
                        b.on_click(cx.listener(|ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.machine_form.confirm_remove = true;
                            cx.notify();
                        }))
                    },
                ),
            );
        }
        col = col.child(buttons);

        // ---- Remove machine's confirmation --------------------------------
        if form.confirm_remove && can_remove {
            let name = form.saved.clone();
            let question = match &name {
                Some(name) => format!(
                    "Remove {name}? Environments open on it keep running until you stop them."
                ),
                None => "Remove the saved machine? Environments open on it keep running until \
                         you stop them."
                    .to_string(),
            };
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .mb_1()
                    .rounded_md()
                    .border_1()
                    .border_color(hx.border)
                    .child(div().text_xs().text_color(hx.tx0).child(question))
                    .child(
                        div()
                            .flex()
                            .gap_1p5()
                            .child(button("env-machine-remove-cancel", "Cancel", true, cx).on_click(
                                cx.listener(|ws, _, window, cx| {
                                    cx.stop_propagation();
                                    ws.machine_form.confirm_remove = false;
                                    ws.env_machine_focus("env-machine-remove", window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(
                                button("env-machine-remove-confirm", "Remove", true, cx)
                                    .border_color(hx.red)
                                    .text_color(hx.red)
                                    .on_click(cx.listener(|ws, _, window, cx| {
                                        cx.stop_propagation();
                                        // The Remove buttons go: the
                                        // keyboard stays in Settings.
                                        ws.env_machine_focus("env-machine-save", window, cx);
                                        ws.env_machine_remove(window, cx);
                                    })),
                            ),
                    ),
            );
        }

        // ---- The line under the buttons -------------------------------------
        if let Some((tone, text)) = &form.line {
            let color = match tone {
                Tone::Plain => hx.tx1,
                Tone::Good => hx.green,
                Tone::Bad => hx.red,
            };
            col = col.child(
                div()
                    .id("env-machine-line")
                    .role(gpui::Role::Status)
                    .aria_label(text.clone())
                    .pb_2()
                    .text_xs()
                    .text_color(color)
                    .child(text.clone()),
            );
        }
        col
    }

    /// Put the keyboard on one of the section's buttons.
    fn env_machine_focus(&self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.settings_focus.control_focus(id.into(), cx);
        window.focus(&handle, cx);
    }
}
