//! Centered confirmation dialogs: quit, remove project, archive/delete,
//! approving a project's hook scripts, and shutting a simulator down. They
//! share one card, one backdrop and one button style, so each dialog only
//! states what it asks.

use super::super::lifecycle::{
    EndConfirm, EndKind, Loss, factory_history_line, offers_archive_instead,
};
use super::super::*;
use gpui::{Div, SharedString, relative};

/// How a dialog button reads.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tone {
    /// The safe, highlighted choice (usually Cancel).
    Primary,
    /// A plain alternative.
    Plain,
    /// A plain, safe choice beside a highlighted one (Cancel next to
    /// Archive instead): it never hovers red.
    Neutral,
    /// Destroys something: red, never the highlighted choice.
    Danger,
}

pub(super) fn dialog_button(
    hx: &HarnessTheme,
    id: &'static str,
    label: impl Into<SharedString>,
    tone: Tone,
) -> gpui::Stateful<Div> {
    let (border, bg, fg, hover) = match tone {
        Tone::Primary => (hx.accent, tint(hx.accent, 0.16), hx.accent, hx.accent),
        Tone::Plain => (hx.border2, hx.surface, hx.tx0, hx.red),
        Tone::Neutral => (hx.border2, hx.surface, hx.tx0, hx.accent),
        Tone::Danger => (tint(hx.red, 0.6), tint(hx.red, 0.12), hx.red, hx.red),
    };
    div()
        .id(id)
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .h(px(34.0))
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_sm()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |d| d.border_color(hover).text_color(hover))
        .child(label.into())
}

/// The removal confirmation's title and text for `removal`.
pub(crate) fn removal_prompt_text(removal: &Removal) -> (String, &'static str) {
    match removal {
        Removal::Project(name) => (
            format!("Remove ‘{name}’?"),
            "It leaves the sidebar. Its files, branches and worktrees stay on disk. Add the folder again to bring it back.",
        ),
        Removal::Archived(root) => (
            format!(
                "Remove ‘{}’?",
                root.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            "It leaves the archived list. Its files stay on disk. Add the folder again to bring it back.",
        ),
        Removal::HookScripts(repo) => (
            format!("Remove {repo}'s scripts?"),
            "This deletes them from openOrchestra's folder; it can't be undone.",
        ),
    }
}

/// The confirmation's text before a ready-made pair replaces `repo`'s own
/// start and stop scripts.
pub(crate) fn script_pair_prompt_text(repo: &str, pair: &worktrees::ScriptPair, drops_listed: bool) -> (&'static str, String) {
    let mut body = format!(
        "This replaces {repo}'s start and stop scripts with the ready-made {} pair. The current ones no longer run. Any you edited are kept as start.sh.prev and stop.sh.prev.",
        pair.label
    );
    if drops_listed {
        body.push_str(" Other scripts listed for start or stop no longer run.");
    }
    ("Replace start and stop scripts?", body)
}

impl HarnessWorkspace {
    /// The card every dialog sits in. Clicks inside it never reach the
    /// backdrop's dismiss handler.
    pub(super) fn dialog_card(
        &self,
        hx: &HarnessTheme,
        title: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w(px(440.0))
            .max_w(relative(0.92))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(title.into()),
            )
    }

    /// Dim the window behind `card`; a click outside it runs `dismiss`.
    pub(super) fn dialog_backdrop(
        &self,
        id: &'static str,
        card: impl IntoElement,
        dismiss: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            // Occlude, not just catch clicks: without it the elements under
            // an overlay still hover, and their tooltips show through it.
            .occlude()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000099))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, _, window, cx| dismiss(ws, window, cx)),
            )
            .child(card)
            .into_any_element()
    }

    /// The keep-or-close-terminals confirmation shown on quit. Clicking the
    /// backdrop cancels the quit — the safe default.
    pub(crate) fn render_close_prompt(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(prompt) = self.close_prompt.as_ref() else {
            return div().into_any_element();
        };
        let n = prompt.session_count;
        let remember = prompt.remember;
        let count_label = format!(
            "{n} terminal session{} still running.",
            if n == 1 { " is" } else { "s are" }
        );

        // Checkbox: a small square that fills with the accent when ticked.
        let checkbox = div()
            .id("close-remember")
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(|ws, _, _, cx| {
                if let Some(p) = ws.close_prompt.as_mut() {
                    p.remember = !p.remember;
                }
                cx.notify();
            }))
            .child(
                div()
                    .size(px(16.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .border_1()
                    .border_color(if remember { hx.accent } else { hx.border2 })
                    .when(remember, |d| d.bg(hx.accent))
                    .when(remember, |d| {
                        d.child(div().text_xs().text_color(rgb(0xffffff)).child("✓"))
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(hx.tx1)
                    .child("Remember my choice"),
            );

        let card = self
            .dialog_card(hx, "Quit openOrchestra?", cx)
            .child(div().text_sm().text_color(hx.tx1).child(format!(
                "{count_label} Keep them running in the background, or close them?"
            )))
            .child(checkbox)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(
                        dialog_button(hx, "close-keep", "Keep running", Tone::Primary)
                            .on_click(cx.listener(|ws, _, _, cx| ws.resolve_quit(true, cx))),
                    )
                    .child(
                        dialog_button(hx, "close-kill", "Close terminals", Tone::Plain)
                            .on_click(cx.listener(|ws, _, _, cx| ws.resolve_quit(false, cx))),
                    ),
            );
        self.dialog_backdrop("close-backdrop", card, |ws, _, cx| ws.cancel_quit(cx), cx)
    }

    /// "Remove ‘x’?" — the confirm step for removing a project or an archived
    /// entry. Cancel is the highlighted, safe choice; clicking outside cancels.
    pub(crate) fn render_removal_prompt(
        &self,
        hx: &HarnessTheme,
        removal: Removal,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, body) = removal_prompt_text(&removal);
        let card = self
            .dialog_card(hx, title, cx)
            .child(div().text_sm().text_color(hx.tx1).child(body))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(
                        dialog_button(hx, "remove-cancel", "Cancel", Tone::Primary).on_click(
                            cx.listener(|ws, _, _, cx| {
                                ws.confirm_removal = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        dialog_button(hx, "remove-confirm", "Remove", Tone::Plain).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.confirm_removal = None;
                                match &removal {
                                    Removal::Project(name) => {
                                        ws.remove_repo(name.clone(), window, cx)
                                    }
                                    Removal::Archived(root) => ws.forget_archived(root, cx),
                                    Removal::HookScripts(repo) => {
                                        ws.clear_project_hooks(repo, window, cx)
                                    }
                                }
                            }),
                        ),
                    ),
            );
        self.dialog_backdrop(
            "remove-backdrop",
            card,
            |ws, _, cx| {
                ws.confirm_removal = None;
                cx.notify();
            },
            cx,
        )
    }

    /// "Replace {repo}'s start and stop scripts?" before a ready-made pair
    /// takes the place of scripts the user wrote. Cancel is the highlighted,
    /// safe choice; clicking outside cancels.
    pub(crate) fn render_ready_confirm(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.ready_confirm.clone()?;
        let pair = worktrees::ready_pair(confirm.pair)?;
        let (title, body) =
            super::super::actions::hooks_edit::ready_confirm_text(&confirm.repo, pair.label);
        let cancel = |ws: &mut Self, cx: &mut Context<Self>| {
            ws.ready_confirm = None;
            cx.notify();
        };
        let card = self
            .dialog_card(hx, title, cx)
            .child(div().text_sm().text_color(hx.tx1).child(body))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(
                        dialog_button(hx, "ready-cancel", "Cancel", Tone::Primary)
                            .on_click(cx.listener(move |ws, _, _, cx| cancel(ws, cx))),
                    )
                    .child(
                        dialog_button(hx, "ready-replace", "Replace", Tone::Plain).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.choose_ready_pair(&confirm.repo, confirm.pair, true, window, cx)
                            }),
                        ),
                    ),
            );
        Some(self.dialog_backdrop("ready-backdrop", card, move |ws, _, cx| cancel(ws, cx), cx))
    }

    /// "Replace start and stop scripts?" before a ready-made pair replaces
    /// scripts the user edited. Cancel is the highlighted, safe choice;
    /// clicking outside cancels.
    pub(crate) fn render_script_pair_prompt(
        &self,
        hx: &HarnessTheme,
        confirm: ScriptPairConfirm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, body) =
            script_pair_prompt_text(&confirm.repo, confirm.pair, confirm.drops_listed);
        let card = self
            .dialog_card(hx, title, cx)
            .child(div().text_sm().text_color(hx.tx1).child(body))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(
                        dialog_button(hx, "script-pair-cancel", "Cancel", Tone::Primary).on_click(
                            cx.listener(|ws, _, _, cx| {
                                ws.confirm_script_pair = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        dialog_button(hx, "script-pair-replace", "Replace", Tone::Plain).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.confirm_script_pair = None;
                                ws.write_script_pair(&confirm.repo, confirm.pair, window, cx);
                            }),
                        ),
                    ),
            );
        self.dialog_backdrop(
            "script-pair-backdrop",
            card,
            |ws, _, cx| {
                ws.confirm_script_pair = None;
                cx.notify();
            },
            cx,
        )
    }

    /// "Shut down <name>?" for the Device tab's Shut down: agents share these
    /// simulators. Cancel is the highlighted, safe choice; clicking outside
    /// cancels.
    pub(crate) fn render_device_shutdown_prompt(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let device = self.device_shutdown_confirm.clone()?;
        let cancel = |ws: &mut Self, cx: &mut Context<Self>| {
            ws.device_shutdown_confirm = None;
            cx.notify();
        };
        let card = self
            .dialog_card(hx, format!("Shut down {}?", device.name), cx)
            .child(div().text_sm().text_color(hx.tx1).child("An agent may be using it."))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(
                        dialog_button(hx, "device-shutdown-cancel", "Cancel", Tone::Primary)
                            .on_click(cx.listener(move |ws, _, _, cx| cancel(ws, cx))),
                    )
                    .child(
                        dialog_button(hx, "device-shutdown-confirm", "Shut down", Tone::Plain)
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                ws.shut_down_device(&device, cx)
                            })),
                    ),
            );
        Some(self.dialog_backdrop(
            "device-shutdown-backdrop",
            card,
            move |ws, _, cx| cancel(ws, cx),
            cx,
        ))
    }

    /// Archive / delete confirmation, naming exactly what would be lost.
    /// Rendered only once the loss check has answered. A delete of a task
    /// with factory runs names their history too, and offers **Archive
    /// instead**, which keeps it in Factories.
    pub(crate) fn render_end_confirm(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let EndConfirm {
            plan,
            losses,
            factory_runs,
            archived,
        } = self.end_confirm.clone()?;
        let losses = losses?;
        let kind = plan.kind;
        let branches: Vec<&str> = plan.members.iter().map(|m| m.branch.as_str()).collect();
        let mut branches_u = branches.clone();
        branches_u.dedup();
        let branch_list = branches_u.join(", ");
        let summary = match kind {
            EndKind::Delete => format!(
                "Removes the worktree folder{} and deletes branch {branch_list}. This can't be undone.",
                if plan.members.len() > 1 { "s" } else { "" }
            ),
            EndKind::Archive => format!(
                "Removes the worktree folder{}. Branch {branch_list} is kept, so committed work stays.",
                if plan.members.len() > 1 { "s" } else { "" }
            ),
        };

        let lost: Vec<&Loss> = losses
            .iter()
            .filter(|l| l.dirty > 0 || (kind == EndKind::Delete && l.unpushed > 0))
            .collect();
        let mut details = div().flex().flex_col().gap_1();
        if lost.is_empty() {
            details = details.child(
                div()
                    .text_sm()
                    .text_color(hx.green)
                    .child("Nothing unsaved: every change is committed and pushed."),
            );
        } else {
            details = details.child(
                div()
                    .text_sm()
                    .text_color(hx.tx1)
                    .child("This will be lost:"),
            );
            for l in lost {
                let mut parts = Vec::new();
                if l.dirty > 0 {
                    parts.push(format!(
                        "{} uncommitted file{}",
                        l.dirty,
                        if l.dirty == 1 { "" } else { "s" }
                    ));
                }
                if kind == EndKind::Delete && l.unpushed > 0 {
                    parts.push(format!(
                        "{} commit{} not on any remote",
                        l.unpushed,
                        if l.unpushed == 1 { "" } else { "s" }
                    ));
                }
                details = details.child(
                    div()
                        .flex()
                        .gap_2()
                        .text_sm()
                        .child(div().text_color(hx.red).child("•"))
                        .child(
                            div()
                                .font_family(hx.font_mono)
                                .text_color(hx.tx0)
                                .child(l.repo.clone()),
                        )
                        .child(div().text_color(hx.red).child(parts.join(", "))),
                );
            }
        }

        let history = (kind == EndKind::Delete)
            .then(|| factory_history_line(factory_runs))
            .flatten()
            .map(|line| div().text_sm().text_color(hx.tx1).child(line));
        // Archiving keeps the task's factory history: offered first, and
        // highlighted in Cancel's place.
        let archive_instead = offers_archive_instead(kind, factory_runs, archived);
        let id = plan.id.clone();
        let archive_button = archive_instead.then(|| {
            dialog_button(hx, "end-archive-instead", "Archive instead", Tone::Primary).on_click(
                cx.listener(move |ws, _, window, cx| {
                    ws.request_end(id.clone(), EndKind::Archive, window, cx)
                }),
            )
        });
        let cancel_tone = if archive_instead {
            Tone::Neutral
        } else {
            Tone::Primary
        };
        let card = self
            .dialog_card(hx, format!("{} ‘{}’?", kind.verb(), plan.title), cx)
            .child(div().text_sm().text_color(hx.tx1).child(summary))
            .child(details)
            .children(history)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .children(archive_button)
                    .child(
                        dialog_button(hx, "end-cancel", "Cancel", cancel_tone)
                            .on_click(cx.listener(|ws, _, _, cx| ws.cancel_end(cx))),
                    )
                    .child(
                        dialog_button(hx, "end-confirm", kind.verb(), Tone::Danger).on_click(
                            cx.listener(move |ws, _, window, cx| {
                                ws.start_end(plan.clone(), window, cx)
                            }),
                        ),
                    ),
            );
        Some(self.dialog_backdrop("end-backdrop", card, |ws, _, cx| ws.cancel_end(cx), cx))
    }

    /// "Run this project's setup scripts?" — committed hooks arrive with the
    /// repository, so they run only after someone has looked at them.
    pub(crate) fn render_hook_trust(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.hook_trust.clone()?;
        let names: Vec<String> = prompt.repos.iter().map(|a| a.name.clone()).collect();
        let approvals = prompt.repos.clone();
        let mut can_run = true;
        let mut list = div().id("trust-scripts").max_h(px(320.)).overflow_y_scroll().flex().flex_col().gap_1();
        for (i, approval) in prompt.repos.iter().enumerate() {
            list = list.child(div().text_sm().child(approval.name.clone()));
            for script in &approval.review.scripts {
                let path = script.path.strip_prefix(&approval.root).unwrap_or(&script.path);
                list = list.child(div().font_family(hx.font_mono).text_sm().child(path.display().to_string()));
                let text = script.text.as_deref().unwrap_or("Can't show this script. It is unreadable, too large or contains binary data.");
                list = list.child(div().pl_3().font_family(hx.font_mono).text_xs().child(text.to_owned()));
                if let Some(diff) = &script.diff {
                    if !diff.is_empty() {
                        list = list.child("Changes since approval")
                            .child(div().pl_3().font_family(hx.font_mono).text_xs().child(diff.clone()));
                    }
                } else if script.text.is_some() && approval.review.previous_approval {
                    // No diff for a script shown in full means no earlier
                    // text; one that can't be shown has no diff either way.
                    list = list.child("No earlier text is available for this script.");
                }
            }
            if approval.review.scripts.iter().any(|s| s.text.is_none()) {
                can_run &= approval.allow_unshown;
                let key = approval.key.clone();
                let print = approval.print.clone();
                list = list.child(div().id(("allow-unshown", i)).cursor_pointer()
                    .child(if approval.allow_unshown { "☑ Allow scripts I can't preview" } else { "☐ Allow scripts I can't preview" })
                    .on_click(cx.listener(move |ws, _, _, cx| {
                        if let Some(a) = ws.hook_trust.as_mut().and_then(|p| p.repos.iter_mut().find(|a| a.key == key && a.print == print)) {
                            a.allow_unshown = !a.allow_unshown;
                        }
                        cx.notify();
                    })));
            }
        }

        let then = prompt.then.clone();
        let (title, skip, run) = hook_trust_words(&then, &names.join(", "));
        let card = self
            .dialog_card(hx, title, cx)
            .child(div().text_sm().text_color(hx.tx1).child(
                "These scripts run on your machine with your permissions. A project's committed scripts arrive with the repository; \
                 your own local and task scripts can be changed by any program running as you, agents included. \
                 Only allow them if you know what they do. You'll be asked again if they change.",
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(dialog_button(hx, "trust-skip", skip, Tone::Primary).on_click(cx.listener(
                        |ws, _, _, cx| ws.decline_hooks(cx),
                    )))
                    .when(can_run, |buttons| buttons.child(dialog_button(hx, "trust-run", run, Tone::Plain).on_click(cx.listener(
                        move |ws, _, window, cx| {
                            ws.trust_hooks_and_run(approvals.clone(), then.clone(), window, cx)
                        },
                    )))),
            );
        Some(self.dialog_backdrop(
            "trust-backdrop",
            card,
            |ws, _, cx| ws.decline_hooks(cx),
            cx,
        ))
    }
}

impl HarnessWorkspace {
    /// "Send web to build-box?": every Start of a built-in environment asks
    /// before anything leaves this Mac. Don't start is the highlighted,
    /// safe choice; Escape and a click outside are Don't start. It opens
    /// with the keyboard on the card itself (so Enter sends nothing); Tab
    /// moves between the two buttons, and Enter or Space presses one.
    pub(crate) fn render_env_consent(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.env_consent.as_ref()?;
        let (title, body) = super::super::environments_builtin::consent_text(prompt);
        let focus = &self.env_consent_focus;
        let mut card = self.dialog_card(hx, title, cx).id("env-consent-card");
        // The text scrolls when there are many warnings, so the buttons
        // stay on screen.
        let mut text = div()
            .id("env-consent-text")
            .max_h(px(320.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for (i, paragraph) in body.into_iter().enumerate() {
            // The warnings (the third paragraph, when there are any) read
            // as advice, in amber.
            let warning = i == 2 && !prompt.plan.warnings.is_empty();
            text = text.child(
                div()
                    .text_sm()
                    .text_color(if warning { hx.amber } else { hx.tx1 })
                    .children(paragraph.lines().map(|l| div().child(l.to_string())).collect::<Vec<_>>()),
            );
        }
        card = card.child(text);
        // A tab stop each, pressed by Enter or Space when focused.
        let accent = hx.accent;
        let button = |id: &'static str, label: &'static str, tone, cx: &mut Context<Self>| {
            let control = focus.control_focus(id.into(), cx);
            dialog_button(hx, id, label, tone)
                .role(gpui::Role::Button)
                .aria_label(label)
                .tab_index(0)
                .track_focus(&control)
                .focus_visible(move |style| style.border_color(accent))
        };
        let skip = button("env-consent-skip", "Don't start", Tone::Primary, cx)
            .on_click(cx.listener(|ws, _, window, cx| ws.env_consent_skip(window, cx)));
        let send = button("env-consent-send", "Send and start", Tone::Plain, cx)
            .on_click(cx.listener(|ws, _, window, cx| ws.env_consent_send(window, cx)));
        let card = card
            .child(div().flex().gap_2().mt_1().child(skip).child(send))
            .child(focus.end());
        // Escape is the modal's Cancel.
        let card = focus
            .card(card, "Send to a machine")
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| {
                cx.stop_propagation();
                ws.env_consent_skip(window, cx);
            }));
        Some(self.dialog_backdrop(
            "env-consent-backdrop",
            card,
            |ws, window, cx| ws.env_consent_skip(window, cx),
            cx,
        ))
    }
}

/// The approval prompt's title and its two buttons, for what approving
/// goes on to do and the projects asked about.
pub(crate) fn hook_trust_words(then: &AfterTrust, names: &str) -> (String, &'static str, &'static str) {
    match then {
        AfterTrust::Setup { starts: false, .. } => {
            (format!("Run setup scripts from {names}?"), "Don't run", "Trust and run")
        }
        // Approving also starts the task's environments after setup.
        AfterTrust::Setup { starts: true, .. } => (
            format!("Run setup scripts from {names} and start the task's environments?"),
            "Don't run",
            "Trust and run",
        ),
        AfterTrust::Start { repos, .. } => (
            if repos.len() > 1 {
                format!("Start the environments with scripts from {names}?")
            } else {
                format!("Start the environment with scripts from {names}?")
            },
            "Don't start",
            "Trust and start",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_approval_prompt_is_worded_for_what_it_runs() {
        let setup = hook_trust_words(&AfterTrust::Setup { autostart: false, starts: false }, "web");
        assert_eq!(setup, ("Run setup scripts from web?".to_string(), "Don't run", "Trust and run"));
        // A new task whose environments start with it: the prompt says so.
        let starts = hook_trust_words(&AfterTrust::Setup { autostart: true, starts: true }, "web");
        assert_eq!(starts.0, "Run setup scripts from web and start the task's environments?");
        let start = AfterTrust::Start { task_id: "t".into(), repos: vec!["web".into()], redeploy: false, auto: false };
        assert_eq!(
            hook_trust_words(&start, "web"),
            (
                "Start the environment with scripts from web?".to_string(),
                "Don't start",
                "Trust and start"
            )
        );
    }

    #[test]
    fn a_prompt_for_several_starts_names_them_all() {
        let both = AfterTrust::Start {
            task_id: "t".into(),
            repos: vec!["web".into(), "api".into()],
            redeploy: false,
            auto: true,
        };
        assert_eq!(
            hook_trust_words(&both, "web, api").0,
            "Start the environments with scripts from web, api?"
        );
    }

    #[test]
    fn replacing_edited_scripts_with_the_sbx_pair_says_what_is_kept() {
        let (title, body) = script_pair_prompt_text("web", &worktrees::SBX, false);
        assert_eq!(title, "Replace start and stop scripts?");
        assert_eq!(
            body,
            "This replaces web's start and stop scripts with the ready-made sbx pair. The current ones no longer run. Any you edited are kept as start.sh.prev and stop.sh.prev."
        );
        let (_, body) = script_pair_prompt_text("web", &worktrees::SBX, true);
        assert!(body.ends_with(" Other scripts listed for start or stop no longer run."));
    }

    #[test]
    fn clearing_a_projects_scripts_asks_first_and_says_it_cant_be_undone() {
        assert_eq!(
            removal_prompt_text(&Removal::HookScripts("web".into())),
            (
                "Remove web's scripts?".to_string(),
                "This deletes them from openOrchestra's folder; it can't be undone."
            )
        );
        assert_eq!(removal_prompt_text(&Removal::Project("web".into())).0, "Remove ‘web’?");
        assert_eq!(
            removal_prompt_text(&Removal::Archived(PathBuf::from("/x/old"))).0,
            "Remove ‘old’?"
        );
    }
}
