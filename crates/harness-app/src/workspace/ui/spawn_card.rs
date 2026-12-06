//! The approval card for an agent's helper request (`oo spawn`): a chip on
//! the target task member's sidebar row while requests wait, and under it,
//! one card per request saying who asks for what where, with **Allow
//! once**, **Always allow this kind for this task** (a helper in the caller's own
//! task only) and **Deny**.

use super::super::*;
use ::oo_hub::{SpawnAnswer, SpawnRequest};

/// `<caller> wants a helper`.
pub(crate) fn card_title(req: &SpawnRequest) -> String {
    format!("{} wants a helper", req.from_name)
}

/// `<kind> in <task> · <repo>: "<message>"`.
pub(crate) fn card_body(req: &SpawnRequest) -> String {
    format!(
        "{} ({}) in {} · {}: \"{}\"",
        req.label, req.kind, req.task_name, req.repo, req.message
    )
}

/// The notification's body: the card's, plus the caller's task when the
/// helper would join another one (as the card says).
pub(crate) fn notification_body(req: &SpawnRequest) -> String {
    if req.task_id == req.from.task_id {
        card_body(req)
    } else {
        format!("{} · asked from {}", card_body(req), req.from_task_name)
    }
}

/// The card's buttons, in order. "Always allow this kind for this task" ("…this
/// worktree" in a project's plain worktree) only when the helper would join
/// the caller's own task: a spawn into another task always asks.
pub(crate) fn card_buttons(req: &SpawnRequest) -> Vec<(&'static str, SpawnAnswer)> {
    let mut out = vec![("Allow once", SpawnAnswer::AllowOnce)];
    if req.task_id == req.from.task_id {
        let always = match ::oo_hub::scope_noun(&req.task_id) {
            "worktree" => "Always allow this kind for this worktree",
            _ => "Always allow this kind for this task",
        };
        out.push((always, SpawnAnswer::AlwaysForTask));
    }
    out.push(("Deny", SpawnAnswer::Deny));
    out
}

/// The chip's label for `n` waiting requests.
fn chip_label(n: usize) -> String {
    if n == 1 {
        "Helper request".to_string()
    } else {
        format!("{n} helper requests")
    }
}

impl HarnessWorkspace {
    /// Spawn requests waiting for the user whose helper would open in this
    /// task member, oldest first.
    fn spawn_requests_for(&self, task_id: &str, worktree_id: &str) -> Vec<&SpawnRequest> {
        self.oo_spawn_requests
            .iter()
            .filter(|r| r.task_id == task_id && r.worktree_id == worktree_id)
            .collect()
    }

    /// The chip on a task member's row while helper requests for it wait.
    /// A click selects the member and opens the cards under the chip.
    pub(crate) fn spawn_request_chip(
        &self,
        hx: &HarnessTheme,
        task_id: &str,
        worktree_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let reqs = self.spawn_requests_for(task_id, worktree_id);
        if reqs.is_empty() {
            return None;
        }
        let label = chip_label(reqs.len());
        let tooltip = reqs
            .iter()
            .map(|r| card_title(r))
            .collect::<Vec<_>>()
            .join("\n");
        let color = hx.amber;
        let open = self
            .oo_spawn_card
            .as_ref()
            .is_some_and(|(t, w)| t == task_id && w == worktree_id);
        let (tid, wid) = (task_id.to_string(), worktree_id.to_string());
        let cards: Vec<AnyElement> = if open {
            reqs.iter()
                .map(|r| self.render_spawn_card(hx, r, cx).into_any_element())
                .collect()
        } else {
            Vec::new()
        };
        Some(
            sidebar_chip(hx, color)
                .id(gpui::SharedString::from(format!(
                    "oo-spawn-{task_id}-{worktree_id}"
                )))
                .relative()
                .flex_none()
                .cursor_pointer()
                .hover(move |d| d.bg(tint(color, 0.25)))
                .tooltip(tip(tooltip))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    // A task's member, or a project's plain worktree.
                    ws.select(
                        crate::workspace::plain_scope::scope_selection(&tid, &wid),
                        window,
                        cx,
                    );
                    ws.oo_spawn_card = Some((tid.clone(), wid.clone()));
                    cx.notify();
                }))
                .child(label)
                .when(open, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_full()
                            .left_0()
                            .mt_1()
                            .child(gpui::deferred(
                                gpui::anchored()
                                    .anchor(gpui::Anchor::TopLeft)
                                    .snap_to_window()
                                    .child(
                                        div()
                                            .id("oo-spawn-cards")
                                            .occlude()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .on_mouse_down_out(cx.listener(|ws, _, _, cx| {
                                                if ws.oo_spawn_card.take().is_some() {
                                                    cx.notify();
                                                }
                                            }))
                                            .children(cards),
                                    ),
                            )),
                    )
                })
                .into_any_element(),
        )
    }

    /// One request's card: who asks, for what where, and the answers.
    fn render_spawn_card(
        &self,
        hx: &HarnessTheme,
        req: &SpawnRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let answering = self.oo_spawn_answering.contains(&req.id);
        let buttons = card_buttons(req).into_iter().map(|(label, answer)| {
            let deny = answer == SpawnAnswer::Deny;
            let accent = if deny { hx.red } else { hx.accent };
            let id = req.id.clone();
            div()
                .id(gpui::SharedString::from(format!(
                    "oo-spawn-{}-{label}",
                    req.id
                )))
                .flex_none()
                .px_2()
                .py(px(2.0))
                .rounded_md()
                .border_1()
                .text_xs()
                .role(gpui::Role::Button)
                .aria_label(label)
                .when(!answering, |d| {
                    d.border_color(accent)
                        .bg(tint(accent, 0.12))
                        .text_color(accent)
                        .cursor_pointer()
                        .hover(move |d| d.bg(tint(accent, 0.24)))
                        .on_click(cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.oo_answer_spawn(&id, answer, cx);
                        }))
                })
                .when(answering, |d| {
                    d.border_color(hx.border2).bg(hx.surface).text_color(hx.tx2)
                })
                .child(label)
        });
        div()
            .id(gpui::SharedString::from(format!(
                "oo-spawn-card-{}",
                req.id
            )))
            // Drawn inside the chip: undo its mono, tight, one-line text.
            .font_family(hx.font_ui)
            .line_height(gpui::phi())
            .whitespace_normal()
            .w(px(300.0))
            .p_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child(card_title(req)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(hx.tx1)
                    // Scrolls: the whole request is read before allowing an
                    // agent that can edit.
                    .id(gpui::SharedString::from(format!(
                        "oo-spawn-body-{}",
                        req.id
                    )))
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .child(card_body(req)),
            )
            .when(req.task_id != req.from.task_id, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(format!("Asked from {}", req.from_task_name)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .pt_1()
                    .children(buttons),
            )
            .when(answering, |d| {
                d.child(div().text_xs().text_color(hx.tx2).child("Answering…"))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::oo_hub::{Identity, Role};

    fn req(from_task: &str, to_task: &str) -> SpawnRequest {
        SpawnRequest {
            id: "r1".into(),
            from: Identity {
                task_id: from_task.into(),
                worktree_id: "wt-api".into(),
                tab_id: "3".into(),
                role: Role::Agent,
            },
            from_name: "api".into(),
            from_task_name: "Alpha".into(),
            kind: "codex".into(),
            task_id: to_task.into(),
            task_name: "Beta".into(),
            worktree_id: "wt-web".into(),
            repo: "web".into(),
            label: "codex helper".into(),
            message: "add a test".into(),
        }
    }

    #[test]
    fn card_offers_always_allow_only_for_own_task() {
        let labels = |r: &SpawnRequest| {
            card_buttons(r)
                .into_iter()
                .map(|(l, _)| l)
                .collect::<Vec<_>>()
        };
        let own = req("task-a", "task-a");
        assert_eq!(
            labels(&own),
            ["Allow once", "Always allow this kind for this task", "Deny"]
        );
        assert_eq!(
            card_buttons(&own)
                .into_iter()
                .map(|(_, a)| a)
                .collect::<Vec<_>>(),
            [
                SpawnAnswer::AllowOnce,
                SpawnAnswer::AlwaysForTask,
                SpawnAnswer::Deny
            ]
        );
        // A project's plain worktree's own agent: "this worktree".
        let plain = req("worktree:app/x", "worktree:app/x");
        assert_eq!(
            labels(&plain),
            ["Allow once", "Always allow this kind for this worktree", "Deny"]
        );
        // Into another task: always asks, so no "always".
        let other = req("task-a", "task-b");
        assert_eq!(labels(&other), ["Allow once", "Deny"]);
        assert_eq!(card_title(&other), "api wants a helper");
        assert_eq!(card_body(&other), "codex helper (codex) in Beta · web: \"add a test\"");
        // The notification says where the ask came from when it is
        // another task, as the card does.
        assert_eq!(
            notification_body(&other),
            "codex helper (codex) in Beta · web: \"add a test\" · asked from Alpha"
        );
        assert_eq!(notification_body(&own), card_body(&own));
        assert_eq!(chip_label(1), "Helper request");
        assert_eq!(chip_label(2), "2 helper requests");
    }
}
