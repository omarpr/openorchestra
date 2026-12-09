//! The workspace side of a factory run's stalled screens and usage limits:
//! reading a stage tab's screen and parking its run on what it shows, and
//! waiting out an agent's limit and continuing it. `factory_screen.rs` and
//! `factory_queue.rs` stay the pure logic these call.

use super::*;

use ::factory::{RunState, Step};
use super::factory::{
    CAPTURE_EVERY, LimitDecision, LimitOutcome, LimitSend, LimitView, LimitWait, agent_on_path, attempt_paths,
    delivered, holding_runs, limit_back, limit_continued, limit_decision, limit_due, limit_due_for, limit_fresh,
    limit_or_park, limit_outcome, limit_switch_agents, limit_switch_note, now_rfc3339, run_stage,
};
use super::factory_screen::{
    LIMIT_NO_RESET_WAIT, ScreenRead, StopCause, limit_note, login_note, permission_note, prompt_line,
    reset_screen, screen_counts, type_failed_note, unknown_note,
};
use super::factory_queue::{held_agents, limit_continues};
use std::time::Instant;

/// Reading a stage tab's screen, and parking its run on what it shows.
impl HarnessWorkspace {
    /// The text on run `run_id`'s tab `tab_id` in pane set `key`, and when
    /// it was read: from the app's own terminal when it can show it; else
    /// the last read of its tmux session, at most `every` × 2 old (another
    /// is started every `every`, off the UI thread, and lands for a later
    /// tick). `None` when it cannot be read, and while the user has the tab
    /// scrolled back.
    pub(super) fn factory_tab_screen(
        &mut self,
        run_id: &str,
        key: &str,
        tab_id: u64,
        every: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(String, Instant)> {
        if let Some(pane) = self.panes.get(key) {
            let tab = pane.tabs.iter().find(|t| t.id == tab_id)?;
            let TabContent::Terminal(term) = &tab.content else {
                return None;
            };
            match term.read(cx).visible_text(cx) {
                crate::terminal_pane::ScreenText::Shown(text) => {
                    return Some((text, Instant::now()));
                }
                crate::terminal_pane::ScreenText::ScrolledBack => return None,
                // No terminal yet: its tmux session may still show it.
                crate::terminal_pane::ScreenText::NotReady => {}
            }
        }
        if !self.has_tmux {
            return None;
        }
        let live = self.factory.runs.get_mut(run_id)?;
        let last = live
            .watch
            .captured
            .as_ref()
            .filter(|(t, _, at)| *t == tab_id && at.elapsed() <= every * 2);
        let screen = last.and_then(|(_, text, at)| Some((text.clone()?, *at)));
        let due = last.is_none_or(|(_, _, at)| at.elapsed() >= every);
        if last.is_none() {
            live.watch.captured = None;
        }
        if due && !live.watch.capturing {
            let asked = live.watch.capture_started();
            let attempts = live.run.attempts.len();
            // `=name:`, the exact session (a bare name also matches a
            // longer one it prefixes); `=name` alone is no pane target.
            let target = format!("={}:", crate::tmux::session_name(key, tab_id));
            let run_id = run_id.to_string();
            cx.spawn_in(window, async move |view, cx| {
                let text = cx
                    .background_spawn(async move {
                        crate::tmux::run_bounded(
                            &["capture-pane", "-p", "-J", "-t", &target],
                            Duration::from_secs(2),
                        )
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    })
                    .await;
                let _ = view.update(cx, |ws, _| {
                    let current = ws.factory_on_attempt(&run_id, attempts, tab_id);
                    if let Some(live) = ws.factory.runs.get_mut(&run_id) {
                        live.watch.capture_landed(tab_id, text, asked, current);
                    }
                });
            })
            .detach();
        }
        screen
    }

    /// Run `run_id`'s agent stopped for `cause`, read from `screen`: a limit
    /// that resets far off, or shows no reset, moves the stage to another
    /// agent ([`Run::limit_switch`](::factory::Run::limit_switch)); else it is waited out
    /// ([`Run::limited`](::factory::Run::limited)); anything else parks the run with its note, which
    /// the notification says too.
    pub(super) fn factory_screen_stop(
        &mut self,
        run_id: &str,
        cause: StopCause,
        screen: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.factory_stage_agent(run_id) else {
            return;
        };
        if let StopCause::Limit { until } = &cause {
            let until = until.map(|u| u.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            if let Some(to) = self.factory_limit_switch_to(run_id, &agent, until.as_deref()) {
                return self.factory_limit_switch(run_id, &agent, &to, window, cx);
            }
        }
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let stage = run_stage(&live.run);
        let parked = match &cause {
            StopCause::Login => "login",
            StopCause::Permission { .. } => "permission",
            StopCause::Trust => "trust",
            StopCause::Limit { .. } | StopCause::Unknown => "unknown",
        };
        let note = match cause {
            StopCause::Limit { until } => {
                let until = until.unwrap_or_else(|| {
                    chrono::Utc::now()
                        + chrono::TimeDelta::from_std(LIMIT_NO_RESET_WAIT).unwrap_or_default()
                });
                let until = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                live.idle_since = None;
                live.limit = LimitWait::default();
                // What is on screen now is stale for the continue, and the
                // record's stamp tells an agent the owner continued.
                live.watch.parked();
                match limit_or_park(&mut live.run, &agent, &until, &now_rfc3339()) {
                    // The third limit in a row parks, as below.
                    Some(note) => note,
                    None => {
                        self.save_factory_run(run_id, cx);
                        return self.apply_factory_step(run_id, Step::Park, window, cx);
                    }
                }
            }
            StopCause::Login => login_note(&agent_display(&agent)),
            StopCause::Permission { line } => permission_note(&stage, &line),
            StopCause::Trust => {
                let line = screen.and_then(|s| prompt_line(&agent, s, live.watch.baseline()));
                permission_note(&stage, line.as_deref().unwrap_or("a folder-trust prompt"))
            }
            StopCause::Unknown => unknown_note(&stage),
        };
        self.factory_park_on_screen(run_id, &note, parked, &agent, window, cx);
    }

    /// Park running run `run_id` with `note`, read from its `agent`'s
    /// screen (`cause`: what [`::factory::ParkedOn`] keeps), and say so.
    pub(super) fn factory_park_on_screen(
        &mut self,
        run_id: &str,
        note: &str,
        cause: &str,
        agent: &AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        if self.factory.runs.get(run_id).is_some_and(|live| live.blueprint.question_stage.is_some()) {
            self.fail_factory_run(run_id, note, window, cx);
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let parked_on = ::factory::ParkedOn {
            cause: cause.to_string(),
            agent: agent.as_str().to_string(),
        };
        live.run.stalled_on(note, parked_on, &now);
        if !live.run.is_stalled() {
            return;
        }
        live.idle_since = None;
        live.watch.parked();
        self.factory_parked_with(run_id, Some(note), cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }
}

/// Waiting out a usage limit: the tick of a limited run, and its continue.
impl HarnessWorkspace {
    /// A tick of run `run_id`, which waits out its agent's usage limit: a
    /// result its agent wrote meanwhile is applied, and an agent the owner
    /// continued in its tab is taken as continued; once the limit is due
    /// ([`limit_due`]), or the user asked to continue now, its screen is
    /// read and the run continues as [`limit_decision`] says.
    pub(super) fn factory_tick_limited(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.factory_stage_agent(run_id);
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let RunState::Limited { until, .. } = &live.run.state else {
            return;
        };
        let until = until.clone();
        // A Restack is rebasing the worktree: nothing wakes its agent.
        if self.factory.restacking.contains(&live.run.task_id) {
            return;
        }
        let Some((_, result_path)) = attempt_paths(live) else {
            return;
        };
        let due = live.limit.now || limit_due(&until, chrono::Utc::now()).is_some();
        let cwd = live.cwd.clone();
        let member_key = live.member_key.clone();
        let tab_id = live.run.current().and_then(|a| a.tab_id);
        let tab_open = tab_id.is_some_and(|t| self.factory_tab_open(&member_key, t));
        let (state, signal_at, reported) = match (tab_id, &kind) {
            (Some(tab_id), Some(kind)) => {
                let target = crate::conductor::AgentTarget::new(&cwd, Some(tab_id));
                let reported = self.conductor.state(&target).is_some();
                let signal_at = self
                    .conductor
                    .signaled_at(&self.agent_selection_target(target, kind));
                (self.agent_tab_state(&cwd, tab_id, kind), signal_at, reported)
            }
            _ => (None, None, false),
        };
        // Its screen only matters once the limit is due.
        let screen = match tab_id {
            Some(tab_id) if due && tab_open => {
                self.factory_tab_screen(run_id, &member_key, tab_id, CAPTURE_EVERY, window, cx)
            }
            _ => None,
        };
        let slot_free = self.factory_limit_slot_free(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let at = Instant::now();
        let due_for = limit_due_for(&mut live.limit, &until, chrono::Utc::now(), at);
        if !slot_free {
            // Its wait for a readable screen starts once a slot is free.
            live.limit.due_since = None;
        }
        // A read from before a menu option was typed says nothing of it.
        let picked_at = live.limit.picked.map(|(_, p)| p);
        let read = match (&kind, &screen, tab_id) {
            (Some(kind), Some((text, read_at)), Some(tab_id))
                if picked_at.is_none_or(|p| *read_at > p) =>
            {
                let counts = screen_counts(kind, text);
                live.watch.observe(
                    tab_id,
                    state,
                    signal_at,
                    Some(ScreenRead {
                        text,
                        at: *read_at,
                        counts,
                    }),
                    at,
                );
                Some(reset_screen(kind, text, chrono::Utc::now(), live.watch.baseline()))
            }
            _ => None,
        };
        // Its record changed since the limit, and it runs (or reports a
        // state this build does not know, which only a change makes
        // news): the owner typed to it. The stamp is seeded on the first
        // tick after a restart.
        let changed = live.watch.back_from_park(true, signal_at);
        let back = limit_back(changed, tab_open, state);
        let polled = live.probe.poll(&result_path);
        let view = LimitView {
            probed: polled.is_some(),
            back,
            busy: live.limit.busy,
            due_for,
            tab_open,
            gone: live.seen_record && !reported,
            picked: live
                .limit
                .picked
                .map(|(n, p)| (n, at.saturating_duration_since(p))),
            screen: read,
            signal: state,
            still_for: live.watch.still_for(),
            moved: live.watch.moved(),
            slot_free,
        };
        match limit_decision(&view) {
            LimitDecision::Wait => {}
            LimitDecision::Apply => {
                let Some(polled) = polled else {
                    return;
                };
                limit_continued(live);
                let now = super::now_stamp();
                let index = live.run.attempts.len().saturating_sub(1);
                let step = match polled {
                    Ok(result) => live.run.apply_result(&live.blueprint, result, &now),
                    Err(e) => live.run.apply_unreadable(&e, &now),
                };
                self.factory_route_result(run_id, index, step, window, cx);
            }
            LimitDecision::Continue => self.factory_limit_go_on(run_id, window, cx),
            LimitDecision::Fresh => self.factory_limit_fresh(run_id, window, cx),
            LimitDecision::Send(send) => {
                live.limit.busy = true;
                self.factory_limit_send(run_id, send, window, cx);
            }
            LimitDecision::ParkLimit => {
                let Some(kind) = kind else {
                    return;
                };
                limit_continued(live);
                let note = limit_note(&agent_display(&kind));
                self.factory_park_on_screen(run_id, &note, "unknown", &kind, window, cx);
            }
            LimitDecision::Stopped(cause) => {
                limit_continued(live);
                let text = screen.as_ref().map(|(text, _)| text.as_str());
                self.factory_screen_stop(run_id, cause, text, window, cx);
            }
        }
    }

    /// The limited runs whose continue is on its way (keys sent, or a menu
    /// option typed): each takes its slot already.
    pub(super) fn factory_limit_reserved(&self) -> usize {
        self.factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken)
            .filter(|l| matches!(l.run.state, RunState::Limited { .. }))
            .filter(|l| l.limit.busy || l.limit.picked.is_some())
            .count()
    }

    /// The limited runs whose limit is due (or **Continue now**), waiting
    /// to continue, each as `(until, id)`: none whose continue is on its
    /// way, or whose task a Restack is rebasing.
    pub(super) fn factory_limits_due(&self) -> Vec<(&str, &str)> {
        let now = chrono::Utc::now();
        self.factory
            .runs
            .values()
            .filter(|l| l.held() && !l.blueprint_broken && !l.limit.busy && l.limit.picked.is_none())
            .filter(|l| !self.factory.restacking.contains(&l.run.task_id))
            .filter_map(|l| match &l.run.state {
                RunState::Limited { until, .. } if l.limit.now || limit_due(until, now).is_some() => {
                    Some((until.as_str(), l.run.id.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether limited run `run_id` may continue now: its turn among the
    /// runs whose limit is due has a free slot ([`limit_continues`]).
    fn factory_limit_slot_free(&self, run_id: &str) -> bool {
        let runs = self.factory_queue_runs();
        let due = self.factory_limits_due();
        limit_continues(&runs, self.prefs.factory_max_active, self.factory_limit_reserved(), &due)
            .iter()
            .any(|id| id == run_id)
    }

    /// Send `send` to limited run `run_id`'s agent, once it is seen alive
    /// there, as `type_into_stage` does; [`Self::factory_limit_sent`] takes
    /// it from there. Without tmux nothing confirms a send: one to an agent
    /// seen alive is taken as sent (a menu option then gets its Enter).
    fn factory_limit_send(
        &mut self,
        run_id: &str,
        send: LimitSend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) else {
            return;
        };
        let attempt = live.run.attempts.len();
        let key = live.member_key.clone();
        let cwd = live.cwd.clone();
        let session = crate::tmux::session_name(&key, tab_id);
        if !self.has_tmux {
            let alive = self.direct_agent_alive(&cwd, tab_id, cx);
            if alive {
                match &send {
                    LimitSend::Line(text) => crate::tmux::send_keys_async(&session, text),
                    LimitSend::Pick(n) => crate::tmux::send_keys_async(&session, &n.to_string()),
                    LimitSend::Enter | LimitSend::Check => {}
                }
            }
            return self.factory_limit_sent(run_id, attempt, tab_id, &send, Some(alive), window, cx);
        }
        let run_id = run_id.to_string();
        let target = crate::conductor::AgentTarget::new(&cwd, Some(tab_id));
        cx.spawn_in(window, async move |view, cx| {
            let job = send.clone();
            let outcome = cx
                .background_spawn(async move {
                    let alive = super::state::tmux_agent_alive(&target, &key);
                    let sent = alive == Some(true)
                        && match &job {
                            LimitSend::Line(text) => crate::tmux::send_keys(&session, text),
                            LimitSend::Pick(n) => crate::tmux::send_key(&session, &n.to_string()),
                            LimitSend::Enter => crate::tmux::send_key(&session, "Enter"),
                            LimitSend::Check => true,
                        };
                    delivered(alive, sent)
                })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.factory_limit_sent(&run_id, attempt, tab_id, &send, outcome, window, cx);
            });
        })
        .detach();
    }

    /// Sending `send` to limited run `run_id`'s agent, on attempt `attempt`
    /// in tab `tab_id`, came to `outcome` ([`delivered`]): the run goes on
    /// as [`limit_outcome`] says.
    #[allow(clippy::too_many_arguments)]
    fn factory_limit_sent(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        send: &LimitSend,
        outcome: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_attempt = self.factory_on_attempt(run_id, attempt, tab_id);
        let kind = self.factory_stage_agent(run_id);
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if !on_attempt || !matches!(live.run.state, RunState::Limited { .. }) {
            live.limit.busy = false;
            return;
        }
        match limit_outcome(&mut live.limit, send, outcome, Instant::now()) {
            LimitOutcome::Picked(_) | LimitOutcome::Retry => cx.notify(),
            LimitOutcome::Continue => self.factory_limit_go_on(run_id, window, cx),
            LimitOutcome::Fresh => self.factory_limit_fresh(run_id, window, cx),
            LimitOutcome::ParkUnread => {
                limit_continued(live);
                self.factory_screen_stop(run_id, StopCause::Unknown, None, window, cx);
            }
            LimitOutcome::ParkUntyped => {
                let Some(kind) = kind else {
                    return;
                };
                let stage = run_stage(&live.run);
                limit_continued(live);
                let note = type_failed_note(&stage, "its agent could not be reached");
                self.factory_park_on_screen(run_id, &note, "unknown", &kind, window, cx);
            }
        }
    }

    /// Limited run `run_id` is running its stage again, with nothing more
    /// typed ([`limit_continued`]); its agent's hold may end.
    fn factory_limit_go_on(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if !limit_continued(live) {
            return;
        }
        self.save_factory_run(run_id, cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// The agent running run `run_id`'s stage moves to now that its `agent`
    /// hit a usage limit that resets at `until` (RFC 3339; `None` when none
    /// was shown): one of [`limit_switch_agents`] as [`Run::limit_switch`](::factory::Run::limit_switch)
    /// picks it, or `None` to wait the limit out.
    fn factory_limit_switch_to(&self, run_id: &str, agent: &AgentKind, until: Option<&str>) -> Option<AgentKind> {
        let live = self.factory.runs.get(run_id)?;
        if live.blueprint.question_stage.is_some() {
            return None;
        }
        let held = held_agents(&holding_runs(self.factory.runs.values(), self.task_store.tasks()));
        // An agent turned off in Settings is not taken.
        let disabled = |kind: &AgentKind| self.prefs.agents.get(kind.as_str()).is_some_and(|p| p.disabled);
        let others = limit_switch_agents(
            &live.blueprint,
            &|kind| !disabled(kind) && agent_on_path(kind),
            &|kind| self.has_command_override(kind),
            &held,
        );
        let others: Vec<&str> = others.iter().map(String::as_str).collect();
        live.run
            .limit_switch(agent.as_str(), until, &now_rfc3339(), &others)
            .map(|kind| AgentKind::from(kind.as_str()))
    }

    /// Run `run_id`'s stage agent `from` hit a far-off usage limit: the
    /// stage starts over in a fresh attempt on `to` ([`Run::switch_agent`](::factory::Run::switch_agent)),
    /// its old tab closes, and a note says so.
    fn factory_limit_switch(
        &mut self,
        run_id: &str,
        from: &AgentKind,
        to: &AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.limit = LimitWait::default();
        live.idle_since = None;
        let stage = run_stage(&live.run);
        let before = live.run.attempts.len();
        let step = live.run.switch_agent(&live.blueprint, from.as_str(), to.as_str(), &now);
        self.save_factory_run(run_id, cx);
        if let Some((task, _)) = self.factory_task(run_id) {
            self.set_note(limit_switch_note(&task, &stage, from, to));
        }
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Limited run `run_id`'s agent is gone (its tab closed, or its process
    /// exited): the stage starts over in a fresh attempt ([`limit_fresh`]).
    fn factory_limit_fresh(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let (before, step) = limit_fresh(live, &now);
        self.save_factory_run(run_id, cx);
        self.close_replaced_tab(run_id, before, window, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// **Continue now** on limited run `run_id`: its limit is taken as due
    /// from now, and it continues as it would at the reset.
    pub(crate) fn factory_continue_now(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(live) = self
            .factory
            .runs
            .get_mut(run_id)
            .filter(|l| l.held() && matches!(l.run.state, RunState::Limited { .. }))
        else {
            return;
        };
        live.limit.now = true;
        self.factory_tick_limited(run_id, window, cx);
        cx.notify();
    }
}
