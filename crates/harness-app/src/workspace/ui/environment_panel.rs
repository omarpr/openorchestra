//! The tools panel's Environment tab: the selected task's environments, one
//! row per member whose project has a start script or runs on the machine
//! in Settings (the built-in backend), and the environments left running
//! from removed tasks, whatever is selected.

use super::super::*;
use crate::workspace::environments::{env_link, expires_text, no_start_line, openable_env_link};
use crate::workspace::environments_builtin::{add_machine_line, row_machine, Backend};
use task_env::{EnvRecord, EnvState};

/// An action a row offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvAction {
    Start,
    Open,
    CopyLink,
    Redeploy,
    Stop,
    ShowOutput,
}

impl EnvAction {
    fn label(self) -> &'static str {
        match self {
            EnvAction::Start => "Start",
            EnvAction::Open => "Open",
            EnvAction::CopyLink => "Copy link",
            EnvAction::Redeploy => "Redeploy",
            EnvAction::Stop => "Stop",
            EnvAction::ShowOutput => "Show output",
        }
    }
}

/// The actions a row in `state` offers, in order.
pub(crate) fn actions(state: EnvState) -> &'static [EnvAction] {
    use EnvAction::*;
    match state {
        EnvState::Stopped => &[Start],
        EnvState::Starting => &[Stop, Redeploy, ShowOutput],
        EnvState::Running => &[Open, CopyLink, Redeploy, Stop, ShowOutput],
        EnvState::Disconnected => &[Redeploy, Stop, ShowOutput],
        EnvState::Stopping => &[ShowOutput],
        EnvState::Failed | EnvState::LeftRunning => &[Start, Stop, ShowOutput],
        EnvState::Ended => &[Start, ShowOutput],
    }
}

/// The actions a row in `state` whose link is `link` shows: [`actions`],
/// with Open only for a link that opens ([`openable_env_link`]).
pub(crate) fn row_actions(state: EnvState, link: Option<&str>) -> Vec<EnvAction> {
    let opens = link.and_then(openable_env_link).is_some();
    actions(state)
        .iter()
        .copied()
        .filter(|&action| action != EnvAction::Open || opens)
        .collect()
}

/// The note under a Left running entry's Dismiss: what dismissing leaves.
pub(crate) fn dismiss_prompt(rec: &EnvRecord) -> String {
    match &rec.last_report.id {
        Some(id) => format!("Dismiss without stopping? Anything still running as {id} stays running."),
        None => "Dismiss without stopping? Anything it started stays running.".into(),
    }
}

fn button(hx: &HarnessTheme, id: String, label: &'static str, enabled: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::SharedString::from(id))
        .flex_none()
        .px_2()
        .py(px(2.0))
        .rounded_md()
        .bg(hx.surface)
        .text_xs()
        .text_color(if enabled { hx.tx0 } else { hx.tx2 })
        .when(enabled, |d| d.cursor_pointer().hover(|d| d.bg(hx.surface_hover)))
        .when(!enabled, |d| d.opacity(0.6))
        .child(label)
}

impl HarnessWorkspace {
    pub(crate) fn render_environment_panel(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .id("environment-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_1();
        let supported = self.envs_supported();
        if !supported {
            body = body.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(hx.amber)
                    .child(task_env::autostart::NEEDS_TMUX),
            );
        }
        let task = self
            .env_selected_task()
            .and_then(|t| self.task_store.get(&t).cloned());
        let left = self.env_left_from_removed();
        match &task {
            Some(task) => body = body.child(self.render_env_task(hx, task, supported, cx)),
            None if left.is_empty() => {
                body = body.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(hx.tx1)
                        .child("Environments belong to tasks"),
                );
            }
            None => {}
        }
        if !left.is_empty() {
            body = body.child(
                div()
                    .mt_2()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.red)
                    .child("Left running from removed tasks"),
            );
            for rec in &left {
                body = body.child(self.render_env_left(hx, rec, cx));
            }
        }
        body.into_any_element()
    }

    fn render_env_task(
        &self,
        hx: &HarnessTheme,
        task: &worktrees::Task,
        supported: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut list = div().flex().flex_col();
        let mut without: Vec<String> = Vec::new();
        let mut need_machine: Vec<String> = Vec::new();
        for m in &task.members {
            let rec = self.envs.store.find(&task.id, &m.repo).cloned();
            let open = rec.as_ref().is_some_and(|r| r.open);
            let backend = self.env_member_backend(&task.id, m);
            match backend {
                Backend::None if !open => {
                    without.push(m.repo.clone());
                    continue;
                }
                Backend::NeedsMachine if !open => {
                    need_machine.push(m.repo.clone());
                    continue;
                }
                _ => {}
            }
            let machine = row_machine(rec.as_ref(), backend, self.envs.machine.as_ref());
            list = list.child(self.render_env_row(hx, &task.id, &m.repo, rec.as_ref(), machine, supported, cx));
        }
        if let Some(line) = add_machine_line(&need_machine) {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(div().flex_1().min_w_0().text_xs().text_color(hx.tx2).child(line))
                    .child(
                        button(hx, "env-add-machine".into(), "Add a machine", true).on_click(cx.listener(
                            |ws, _, window, cx| {
                                ws.open_settings(SettingsSection::Environments, window, cx);
                            },
                        )),
                    ),
            );
        }
        if let Some(line) = no_start_line(&without) {
            let repo = without[0].clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(div().flex_1().min_w_0().text_xs().text_color(hx.tx2).child(line))
                    .child(
                        button(hx, "env-edit-scripts".into(), "Edit scripts", true).on_click(cx.listener(
                            move |ws, _, window, cx| {
                                ws.open_project_hooks(&repo, HookScriptPhase::Start, window, cx);
                            },
                        )),
                    ),
            );
        }
        list.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_env_row(
        &self,
        hx: &HarnessTheme,
        task_id: &str,
        repo: &str,
        rec: Option<&EnvRecord>,
        machine: Option<String>,
        supported: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = rec.map_or(EnvState::Stopped, |r| self.envs.state(r));
        let report = rec.map(|r| self.envs.report(r).clone()).unwrap_or_default();
        let link = rec.and_then(|r| env_link(r, &report, state));
        let mark = task_env::mark(state);
        let mut detail: Vec<String> = Vec::new();
        match (&link, &report.id) {
            (Some(link), _) => detail.push(link.trim_start_matches("http://").to_string()),
            (None, Some(id)) => detail.push(id.clone()),
            _ => {}
        }
        if let Some(expires) = report.expires {
            detail.push(expires_text(expires, now_epoch()));
        }
        let mut notes: Vec<String> = Vec::new();
        if report.stale {
            notes.push("stale".into());
        }
        if let Some(note) = &report.note {
            notes.push(note.clone());
        }
        if let Some(r) = rec {
            if let Some(n) = self.envs.notes.get(&r.name) {
                notes.push(n.clone());
            }
            if state == EnvState::LeftRunning
                && let Some(id) = &report.id
                && link.is_some()
            {
                notes.push(format!("id {id}"));
            }
        }
        let stop_error = rec.and_then(|r| r.last_stop_error.clone());
        let output = rec.and_then(|r| self.envs.output.get(&r.name).cloned());
        let name = rec.map(|r| r.name.clone());
        let key = format!("{task_id}-{repo}");

        let mut buttons = div().flex().flex_wrap().gap_1().mt_1();
        for action in row_actions(state, link.as_deref()) {
            let enabled = supported || !matches!(action, EnvAction::Start | EnvAction::Redeploy);
            let id = format!("env-{}-{key}", action.label().to_lowercase().replace(' ', "-"));
            let (task_id, repo, name, link) =
                (task_id.to_string(), repo.to_string(), name.clone(), link.clone());
            let mut b = button(hx, id, action.label(), enabled);
            if enabled {
                b = b.on_click(cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    match action {
                        EnvAction::Start => ws.env_start(&task_id, &repo, false, false, window, cx),
                        EnvAction::Redeploy => {
                            if let Some(n) = &name {
                                ws.env_redeploy(n, window, cx)
                            }
                        }
                        EnvAction::Stop => {
                            if let Some(n) = &name {
                                ws.env_stop(n, cx)
                            }
                        }
                        EnvAction::ShowOutput => {
                            if let Some(n) = &name {
                                ws.env_show_output(n, window, cx)
                            }
                        }
                        EnvAction::Open => {
                            if let Some(l) = &link {
                                ws.env_open(l, cx)
                            }
                        }
                        EnvAction::CopyLink => {
                            if let Some(l) = &link {
                                ws.env_copy(l, cx)
                            }
                        }
                    }
                }));
            }
            buttons = buttons.child(b);
        }

        div()
            .id(gpui::SharedString::from(format!("env-row-{key}")))
            .flex()
            .flex_col()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(120.0))
                            .truncate()
                            .text_sm()
                            .font_family(hx.font_mono)
                            .text_color(hx.tx0)
                            .child(repo.to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(super::rail::mark_color(hx, mark)),
                    )
                    .child(div().flex_none().text_xs().text_color(hx.tx1).child(state.label()))
                    .when_some(machine, |d, m| {
                        d.child(div().flex_none().text_xs().text_color(hx.tx2).child(format!("on {m}")))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(hx.font_mono)
                            .text_color(hx.tx2)
                            .child(detail.join("   ")),
                    ),
            )
            .when(!notes.is_empty(), |d| {
                d.child(div().text_xs().text_color(hx.tx2).child(notes.join(" \u{b7} ")))
            })
            .when_some(stop_error, |d, e| {
                d.child(
                    div()
                        .mt_1()
                        .text_xs()
                        .font_family(hx.font_mono)
                        .text_color(hx.red)
                        .child(e),
                )
            })
            .child(buttons)
            .when_some(output, |d, text| d.child(output_block(hx, text)))
            .into_any_element()
    }

    fn render_env_left(&self, hx: &HarnessTheme, rec: &EnvRecord, cx: &mut Context<Self>) -> AnyElement {
        let state = self.envs.state(rec);
        let stopping = state == EnvState::Stopping;
        let link = rec.last_report.url.clone();
        let mut detail = vec![rec.name.clone()];
        if let Some(id) = &rec.last_report.id {
            detail.push(format!("id {id}"));
        }
        if let Some(link) = &link {
            detail.push(link.clone());
        }
        // Only for the launch Dismiss was first clicked on: a row a poll has
        // moved to another launch since asks again.
        let confirming = self
            .envs
            .confirm_dismiss
            .as_ref()
            .is_some_and(|(n, tab)| *n == rec.name && *tab == rec.tab_id);
        let name = rec.name.clone();
        let mut buttons = div().flex().gap_1().mt_1();
        if confirming {
            let (n1, n2) = (name.clone(), name.clone());
            // The launch the first click was on.
            let tab_id = rec.tab_id;
            buttons = buttons
                .child(
                    button(hx, format!("env-dismiss-yes-{name}"), "Dismiss", true).on_click(cx.listener(
                        move |ws, _, _, cx| ws.env_dismiss(&n1, tab_id, cx),
                    )),
                )
                .child(
                    button(hx, format!("env-dismiss-no-{n2}"), "Cancel", true).on_click(cx.listener(
                        |ws, _, _, cx| {
                            ws.envs.confirm_dismiss = None;
                            cx.notify();
                        },
                    )),
                );
        } else {
            let (n1, n2, n3) = (name.clone(), name.clone(), name.clone());
            let tab_id = rec.tab_id;
            buttons = buttons
                .child(
                    button(hx, format!("env-retry-{name}"), "Retry", !stopping).when(!stopping, |b| {
                        b.on_click(cx.listener(move |ws, _, _, cx| ws.env_stop(&n1, cx)))
                    }),
                )
                .child(
                    button(hx, format!("env-left-output-{name}"), "Show output", true).on_click(cx.listener(
                        move |ws, _, window, cx| ws.env_show_output(&n2, window, cx),
                    )),
                )
                .child(
                    button(hx, format!("env-dismiss-{name}"), "Dismiss", !stopping).when(!stopping, |b| {
                        b.on_click(cx.listener(move |ws, _, _, cx| {
                            ws.envs.confirm_dismiss = Some((n3.clone(), tab_id));
                            cx.notify();
                        }))
                    }),
                );
        }
        div()
            .id(gpui::SharedString::from(format!("env-left-{name}")))
            .flex()
            .flex_col()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(hx.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(super::rail::mark_color(hx, task_env::mark(state))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(hx.font_mono)
                            .text_color(hx.tx0)
                            .child(detail.join("   ")),
                    )
                    .child(div().flex_none().text_xs().text_color(hx.tx2).child(rec.task_name.clone())),
            )
            .when_some(rec.last_stop_error.clone(), |d, e| {
                d.child(
                    div()
                        .mt_1()
                        .text_xs()
                        .font_family(hx.font_mono)
                        .text_color(hx.red)
                        .child(e),
                )
            })
            .when(confirming, |d| {
                d.child(div().mt_1().text_xs().text_color(hx.amber).child(dismiss_prompt(rec)))
            })
            .child(buttons)
            .when_some(self.envs.output.get(&name).cloned(), |d, text| d.child(output_block(hx, text)))
            .into_any_element()
    }
}

fn output_block(hx: &HarnessTheme, text: String) -> impl IntoElement {
    div()
        .mt_1()
        .p_2()
        .rounded_md()
        .bg(hx.bg0)
        .border_1()
        .border_color(hx.border)
        .text_xs()
        .font_family(hx.font_mono)
        .text_color(hx.tx1)
        .children(text.lines().map(|l| div().child(l.to_string())).collect::<Vec<_>>())
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_offers_its_actions() {
        use EnvAction::*;
        assert_eq!(actions(EnvState::Stopped), &[Start]);
        assert_eq!(actions(EnvState::Starting), &[Stop, Redeploy, ShowOutput]);
        assert_eq!(actions(EnvState::Running), &[Open, CopyLink, Redeploy, Stop, ShowOutput]);
        assert_eq!(actions(EnvState::Disconnected), &[Redeploy, Stop, ShowOutput]);
        assert_eq!(actions(EnvState::Stopping), &[ShowOutput]);
        assert_eq!(actions(EnvState::Failed), &[Start, Stop, ShowOutput]);
        assert_eq!(actions(EnvState::Ended), &[Start, ShowOutput]);
        assert_eq!(actions(EnvState::LeftRunning), &[Start, Stop, ShowOutput]);
    }

    #[test]
    fn open_is_offered_only_for_a_web_link() {
        use EnvAction::*;
        let shown = |link| row_actions(EnvState::Running, link);
        assert_eq!(shown(Some("http://localhost:41002")), [Open, CopyLink, Redeploy, Stop, ShowOutput]);
        assert_eq!(shown(Some("https://x.dev")), [Open, CopyLink, Redeploy, Stop, ShowOutput]);
        for link in [Some("file:///tmp/x.command"), Some("ssh://host"), Some("mailto:a@b.c"), Some("docs/x.md"), None] {
            assert_eq!(shown(link), [CopyLink, Redeploy, Stop, ShowOutput], "{link:?}");
        }
        assert_eq!(row_actions(EnvState::Stopped, Some("https://x.dev")), [Start]);
    }

    #[test]
    fn dismissing_names_the_id_left_behind() {
        let mut rec: EnvRecord = serde_json::from_value(serde_json::json!({
            "name": "oo-t-web", "task_id": "t", "task_slug": "t", "task_name": "T",
            "repo": "web", "worktree": "/wt", "pane_key": "k", "tab_id": 1, "port": 41000,
            "opened_at": 0, "open": true, "has_stop_copy": true
        }))
        .unwrap();
        assert!(dismiss_prompt(&rec).contains("Anything it started"));
        rec.last_report.id = Some("vm-42".into());
        assert!(dismiss_prompt(&rec).contains("vm-42"));
    }
}
