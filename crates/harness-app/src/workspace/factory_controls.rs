//! The workspace side of the user's controls on a running factory stage: Stop,
//! Pause, Resume and Nudge, called from the Factory view's run header, and the
//! idea-level stop and unpause behind them.

use super::*;

use ::factory::{RunState, Step};
use super::factory_board::{AgentWatch, RowMarkDone};
use super::factory::{
    DiskMarkDone, ITEM_MARK_DONE_NOTE, agent_watch, attempt_paths, chain_allows_mark_done, mark_done_on_disk,
    mark_done_run, nudge_line, nudge_ready, pause_ready, resume_line, run_stage, stop_run, stopped_chain_done,
};
use super::factory_workflows::workflow_named;

/// The user's controls on a running stage: Stop, Pause, Resume and Nudge,
/// called from the Factory view's run header.
impl HarnessWorkspace {
    /// Stop run `run_id`: close its current attempt's tab, so its agent
    /// stops working the worktree, and fail the run with
    /// [`::factory::STOPPED_REASON`]. Retry starts the stage again.
    pub(crate) fn factory_stop(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        // Stop on any run of a split idea's chain stops the whole chain.
        if let Some(idea) = self.factory_chain_of(run_id)
            && self
                .factory
                .runs
                .get(&idea)
                .is_some_and(|l| matches!(l.run.state, RunState::Split { .. }))
        {
            return self.factory_stop_idea(&idea, window, cx);
        }
        let Some(live) = self
            .factory
            .runs
            .get(run_id)
            .filter(|l| l.held() && l.run.is_active())
        else {
            return;
        };
        // The handoff stage, or a stage whose tab is not open yet, has none.
        if let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) {
            let key = live.member_key.clone();
            self.close_tab_in(&key, tab_id, window, cx);
        }
        let now = super::now_stamp();
        let tasks_root = self.data_dir.join("tasks");
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.typing_answer = None;
        live.idle_since = None;
        // An idea stopped on its plan's approval loses the items a split
        // left on disk, which the stopped idea would otherwise keep.
        let runs_dir = ::factory::runs_dir(&tasks_root, &live.task_slug);
        let step = stop_run(&mut live.run, &live.blueprint, &runs_dir, &now);
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// **Mark as done** on run `run_id`, stuck: close its current attempt's
    /// tab, so its agent stops working the worktree, and complete the run
    /// by hand ([`mark_done_run`]), not as a failure. Nothing is pushed, no
    /// PR is opened or changed and no work of the run's is touched; only a
    /// rebase it left in progress is aborted, as on Stop. An item
    /// counts as completed: its chain goes on as after a normal completion
    /// ([`Self::factory_chain_finished`]), so it is marked only in its turn
    /// and, unless it is the last, once started ([`chain_allows_mark_done`]),
    /// else a note says why. Only the run itself is marked, never its whole
    /// chain; a split idea (its items carry the work) is not marked.
    pub(crate) fn factory_mark_done(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        // An idea split into items (stopped or not) is moved on by them.
        if self.factory_chain_of(run_id).as_deref() == Some(run_id) {
            return;
        }
        // An item only in its turn, and once the next item has a branch
        // to be cut from.
        if let Some((idea, _)) = self.factory_item_of(run_id) {
            let items = self.factory_chain_items(&idea);
            let allowed = self
                .factory
                .runs
                .get(run_id)
                .is_some_and(|l| chain_allows_mark_done(&l.run, &items));
            if !allowed {
                let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
                self.set_error_note(format!("‘{task}’: {ITEM_MARK_DONE_NOTE}"));
                cx.notify();
                return;
            }
        }
        let Some(live) = self.factory.runs.get(run_id).filter(|l| {
            l.held() && !matches!(l.run.state, RunState::Completed | RunState::Split { .. })
        }) else {
            return;
        };
        if let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) {
            let key = live.member_key.clone();
            self.close_tab_in(&key, tab_id, window, cx);
        }
        let now = super::now_stamp();
        let tasks_root = self.data_dir.join("tasks");
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.typing_answer = None;
        live.idle_since = None;
        let runs_dir = ::factory::runs_dir(&tasks_root, &live.task_slug);
        if mark_done_run(&mut live.run, &live.blueprint, &runs_dir, &now) != Step::Finish {
            return;
        }
        // As a completion's `Step::Finish` does, without its "finished"
        // notification: the owner just did this.
        self.save_factory_run(run_id, cx);
        // Marked at a conflict or catch-up stage: the rebase it may have
        // left is aborted, as on Stop, before the chain's next item can
        // put the worktree on its branch (it waits on the abort,
        // [`queued_waits_on_jobs`]).
        self.factory_abort_left_rebase(run_id, cx);
        self.factory_chain_finished(run_id, cx);
        // The last item of a stopped chain: the idea is done with too.
        if let Some((idea, _)) = self.factory_item_of(run_id) {
            let items = self.factory_chain_items(&idea);
            if let Some(live) = self
                .factory
                .runs
                .get_mut(&idea)
                .filter(|l| l.held() && stopped_chain_done(&l.run, &items))
            {
                live.run.mark_done(&live.blueprint, &now);
                self.save_factory_run(&idea, cx);
            }
        }
        cx.notify();
        // Its slot, and its chain's next item, may start.
        self.factory_drain_queue(window, cx);
    }

    /// The row menu's **Mark as done** on run `run_id`: what its row offers
    /// now ([`Self::factory_row_mark_done`]) decides, so a run that left
    /// Failed since the menu opened (retried elsewhere) is left alone.
    pub(crate) fn factory_row_mark_done_click(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offer = self
            .factory_board
            .iter()
            .find(|e| e.run.id == run_id)
            .map_or(RowMarkDone::None, |e| self.factory_row_mark_done(e));
        // The board is read in the background: a run loaded here goes by
        // its own state too.
        let loaded_failed = self
            .factory
            .runs
            .get(run_id)
            .is_none_or(|l| matches!(l.run.state, RunState::Failed { .. }));
        match offer {
            RowMarkDone::Live if loaded_failed => self.factory_mark_done(run_id, window, cx),
            RowMarkDone::History if loaded_failed => self.factory_mark_done_history(run_id, cx),
            _ => cx.notify(),
        }
    }

    /// The row menu's **Mark as done** on failed run `run_id` that is
    /// history ([`RowMarkDone::History`]: its task is archived, or a later
    /// run replaced it): marked done and saved, and nothing else. No tab is
    /// closed, no rebase aborted, no chain moved on and no queued run
    /// started, as its worktree is gone or the later run's. A run this
    /// instance has loaded (and holds) is marked there; any other is marked
    /// on disk under its lease ([`mark_done_on_disk`]), never loaded. The
    /// board is read again, its archived task's entries with it.
    pub(crate) fn factory_mark_done_history(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(e) = self.factory_board.iter().find(|e| e.run.id == run_id) else {
            return;
        };
        if self.factory_row_mark_done(e) != RowMarkDone::History {
            return;
        }
        let slug = e.task_slug.clone();
        let task = e.task_name.clone();
        // A failed run never awaits a split's approval, the one thing the
        // workflow is read for: the current one of its name stands in for
        // a saved one that cannot be read.
        let bp = self
            .factory_entry_blueprint(e)
            .unwrap_or_else(|| workflow_named(&self.factory.workflows, &e.run.blueprint))
            .clone();
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &slug);
        let now = super::now_stamp();
        // Loaded here: never leased a second time (this instance holds it).
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if !live.held() || !matches!(live.run.state, RunState::Failed { .. }) {
                return;
            }
            live.typing_answer = None;
            live.idle_since = None;
            if mark_done_run(&mut live.run, &live.blueprint, &runs_dir, &now) == Step::Finish {
                self.save_factory_run(run_id, cx);
            }
            cx.notify();
            return;
        }
        match mark_done_on_disk(&runs_dir, run_id, &bp, &now) {
            Ok(DiskMarkDone::Marked | DiskMarkDone::Unchanged) => {}
            Ok(DiskMarkDone::Elsewhere) => {
                self.set_error_note(format!(
                    "‘{task}’: another openOrchestra instance is running this run."
                ));
                cx.notify();
                return;
            }
            Err(e) => log::warn!("could not mark factory run {run_id} done: {e}"),
        }
        self.factory_load.drop_archived(&mut self.factory_archived, &slug);
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// Stop split idea `idea` ([`Run::stop_idea`](::factory::Run::stop_idea)): its current item's tab
    /// closes, that item and every queued or held one are marked "stopped
    /// by you" (kept on disk), and the idea is Failed. Retry on any run of
    /// the chain resumes it at the stopped item.
    fn factory_stop_idea(&mut self, idea: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(idea).filter(|l| l.held()) else {
            return;
        };
        let bp = live.blueprint.clone();
        let key = live.member_key.clone();
        let mut idea_run = live.run.clone();
        let mut items = self.factory_chain_items(idea);
        // The tabs of the items still at work, read before the stop.
        let tabs: Vec<u64> = items
            .iter()
            .filter(|r| r.is_active())
            .filter_map(|r| r.current().and_then(|a| a.tab_id))
            .collect();
        let active: Vec<String> = items.iter().filter(|r| r.is_active()).map(|r| r.id.clone()).collect();
        let now = super::now_stamp();
        if !idea_run.stop_idea(&mut items, &bp, &now) {
            return;
        }
        for tab_id in tabs {
            self.close_tab_in(&key, tab_id, window, cx);
        }
        for item in &items {
            if let Some(live) = self.factory.runs.get_mut(&item.id) {
                live.typing_answer = None;
                live.idle_since = None;
            }
        }
        // The items first: a stopped idea whose items were not saved yet
        // is repaired on load ([`repair_stopped_chain`]).
        self.factory_put_chain_items(items, cx);
        // An item stopped at its conflict stage leaves no rebase behind.
        for id in &active {
            self.factory_abort_left_rebase(id, cx);
        }
        if let Some(live) = self.factory.runs.get_mut(idea) {
            live.run = idea_run;
        }
        self.save_factory_run(idea, cx);
        cx.notify();
        // The stopped item's slot is free.
        self.factory_drain_queue(window, cx);
    }

    /// Pause run `run_id`'s running stage: mark it paused, so the tick
    /// neither nudges nor parks its idle agent, and press Escape in its tab
    /// to interrupt the agent. Should the agent not be there, or the key not
    /// go through, the pause is undone and the tick handles the stage as
    /// before. Needs tmux to press the key; without it nothing happens.
    pub(crate) fn factory_pause(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_tmux || !self.factory_actionable(run_id, cx) {
            return;
        }
        if !self.factory_pause_ready(run_id) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        // No tab to interrupt: a pause would never be undone.
        let Some(tab_id) = live.run.current().and_then(|a| a.tab_id) else {
            return;
        };
        if !live.run.pause() {
            return;
        }
        let attempt = live.run.attempts.len();
        let key = live.member_key.clone();
        let target = crate::conductor::AgentTarget::new(&live.cwd, Some(tab_id));
        let session = crate::tmux::session_name(&key, tab_id);
        self.save_factory_run(run_id, cx);
        cx.notify();
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let pressed = cx
                .background_spawn(async move {
                    super::state::tmux_agent_alive(&target, &key) == Some(true)
                        && crate::tmux::send_key(&session, "Escape")
                })
                .await;
            if pressed {
                return;
            }
            let _ = view.update(cx, |ws, cx| ws.factory_unpause(&run_id, attempt, tab_id, cx));
        })
        .detach();
    }

    /// `factory_pause` could not interrupt the agent: undo the pause, if the
    /// run is still paused on that attempt and tab.
    fn factory_unpause(
        &mut self,
        run_id: &str,
        attempt: usize,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_on_attempt(run_id, attempt, tab_id) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        if !live.run.resume() {
            return;
        }
        self.save_factory_run(run_id, cx);
        cx.notify();
    }

    /// Resume run `run_id`'s paused stage: clear the pause and tell its
    /// agent to carry on, once it is confirmed running there.
    pub(crate) fn factory_resume(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let Some((prompt_path, result_path)) = attempt_paths(live) else {
            return;
        };
        if !live.run.resume() {
            return;
        }
        // The wait for a result starts again from now.
        live.idle_since = None;
        self.save_factory_run(run_id, cx);
        let text = resume_line(&result_path, &prompt_path);
        self.type_into_stage(run_id, text, false, window, cx);
        cx.notify();
    }

    /// Nudge run `run_id`'s running or stalled stage now, as the tick does
    /// after an agent sits idle: count it, and tell the agent where its
    /// result goes, once it is confirmed running there. A nudge that does
    /// not reach the agent is taken back (see `factory_agent_gone`).
    pub(crate) fn factory_nudge(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        if !self.factory_nudge_ready(run_id) {
            if let (Some((task, _)), Some(live)) =
                (self.factory_task(run_id), self.factory.runs.get(run_id))
            {
                let stage = run_stage(&live.run);
                self.set_note(format!(
                    "‘{task}’: the {stage} agent isn't idle, so it was not nudged; answer in its tab."
                ));
            }
            return;
        }
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let Some((prompt_path, result_path)) = attempt_paths(live) else {
            return;
        };
        if !live.run.nudge() {
            return;
        }
        // The next wait starts after the nudge.
        live.idle_since = None;
        self.save_factory_run(run_id, cx);
        let text = nudge_line(&result_path, &prompt_path);
        self.type_into_stage(run_id, text, true, window, cx);
        cx.notify();
    }

    /// Whether run `run_id`'s stage agent may be nudged ([`nudge_ready`]).
    pub(crate) fn factory_nudge_ready(&self, run_id: &str) -> bool {
        let (Some(live), Some(kind)) = (
            self.factory.runs.get(run_id),
            self.factory_stage_agent(run_id),
        ) else {
            return false;
        };
        let state = live
            .run
            .current()
            .and_then(|a| a.tab_id)
            .and_then(|tab_id| self.agent_tab_state(&live.cwd, tab_id, &kind));
        nudge_ready(state, live.watch.still_for().is_some())
    }

    /// What this instance has seen of run `run_id`'s stage agent (see
    /// [`agent_watch`]); `None` for a run it does not drive or a stage with
    /// no agent tab.
    pub(crate) fn factory_agent_watch(&self, run_id: &str) -> Option<AgentWatch> {
        let live = self.factory.runs.get(run_id)?;
        agent_watch(
            live.held(),
            live.run.current().is_some_and(|a| a.tab_id.is_some()),
            live.seen_record,
            live.idle_since.map(|at| at.elapsed()),
        )
    }

    /// Whether run `run_id`'s stage agent can take a Pause's Escape now, for
    /// a run this instance drives (see [`pause_ready`]).
    pub(crate) fn factory_pause_ready(&self, run_id: &str) -> bool {
        self.factory
            .runs
            .get(run_id)
            .filter(|l| l.held())
            .is_some_and(|l| pause_ready(l.seen_record, l.typing_answer.as_deref()))
    }

    /// Whether a stage's agent can be paused: pressing its key needs tmux.
    pub(crate) fn factory_can_pause(&self) -> bool {
        self.has_tmux
    }
}
