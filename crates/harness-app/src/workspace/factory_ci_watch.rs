//! The workspace side of the `watch_ci` stage: push the task's branch, poll
//! the PR's checks and hand each poll to the pure decision logic in
//! `factory_ci.rs` (which has no gpui and no clock), and act on its verdict.

use super::*;

use super::factory_ci::{
    CI_LOGS_TIMEOUT, CI_POLL, CI_READ_TIMEOUT, CiDecision, PR_MERGED_NOTE,
    ci_failures_text, ci_logs_timed_out, ci_outputs, merged_outputs,
    no_ci_stacked_outputs, pr_stacked, stacked_decision,
};
use super::factory::{
    CiWatch, WatchStart, ci_poll_decision, ci_poll_failures, ci_poll_read, expect_link, linked, open_pr_url,
    push_for_watch, watch_start, watching_ci,
};
use super::factory_restack::{DeadlineRunner, run_branch};
use super::factory_link::Linked;
use futures::future::Either;
use std::time::Instant;

impl HarnessWorkspace {

    /// A `watch_ci` stage: push the task's branch (a no-op when the remote
    /// is current) and note the pushed commit, then poll the checks on that
    /// commit of the PR the `open_pr` stage opened, now and every
    /// [`CI_POLL`] (each read given [`CI_READ_TIMEOUT`]), until
    /// [`ci_decision`] calls them green or red or stops the run. The
    /// watcher ends as soon as the run leaves this attempt (Stop, Retry), so
    /// a late poll never lands on a later stage.
    pub(super) fn run_factory_watch_ci(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.factory_member(run_id).and_then(|m| {
            let live = self.factory.runs.get(run_id)?;
            Some(run_branch(&live.run, &m.branch))
        });
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let attempt = live.run.attempts.len();
        live.watching = Some(attempt);
        live.ci_watch = None;
        let pr_url = open_pr_url(&live.run, &live.blueprint);
        let cwd = live.cwd.clone();
        let item = live.run.item;
        let (pr_url, branch) = match (pr_url, branch) {
            (Some(url), Some(branch)) => (url, branch),
            (None, _) => return self.fail_factory_run(run_id, "no PR is open to watch", window, cx),
            (_, None) => {
                return self.fail_factory_run(run_id, "the task's worktree is gone", window, cx);
            }
        };
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let push_cwd = cwd.clone();
            let read_url = pr_url.clone();
            // Whether the repo has CI, and its default branch (which an
            // item's PR is not stacked on), are read once, with the push.
            // The link found here guards every read of the watch.
            let start = cx
                .background_spawn(async move {
                    let link = match expect_link(repo_root.as_deref(), &push_cwd, git_config) {
                        Ok(link) => link,
                        Err(note) => return WatchStart::Failed(note),
                    };
                    let runner = linked(&link, hardened);
                    let push = |r: &Linked<DeadlineRunner>| push_for_watch(r, r.inner(), &push_cwd, &branch);
                    watch_start(link.clone(), runner.clone(), &push_cwd, &read_url, push)
                })
                .await;
            let (pushed, has_workflows, default, link) = match start {
                WatchStart::Pushed { commit, has_workflows, default, link } => {
                    (commit, has_workflows, default, link)
                }
                WatchStart::Merged => {
                    view.update_in(cx, |ws, window, cx| {
                        ws.factory_ci_merged(&run_id, attempt, None, Vec::new(), window, cx)
                    })
                    .ok();
                    return;
                }
                WatchStart::Failed(note) => {
                    view.update_in(cx, |ws, window, cx| {
                        ws.factory_ci_pushed(&run_id, attempt, Err(note), window, cx)
                    })
                    .ok();
                    return;
                }
            };
            let started = view
                .update_in(cx, |ws, window, cx| {
                    ws.factory_ci_pushed(&run_id, attempt, Ok(pushed), window, cx)
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            // The read in flight and how long after the push it started. A
            // read that has not answered in time counts as a failed one, and
            // is waited on again at the next wake rather than started anew,
            // so a hung `gh` holds one thread, not one per poll.
            let mut reading = None;
            // The PR's base as last read: whether it is stacked follows it.
            let mut base: Option<String> = None;
            while let Some((pushed, pushed_at, dir)) = view
                .update(cx, |ws, _| ws.factory_ci_target(&run_id, attempt))
                .ok()
                .flatten()
            {
                let (read, since) = reading.take().unwrap_or_else(|| {
                    let (cwd, pr_url, link) = (cwd.clone(), pr_url.clone(), link.clone());
                    let read = cx.background_spawn(async move {
                        ci_poll_read(&link, linked(&link, hardened), &cwd, &pr_url)
                    });
                    (read, pushed_at.elapsed())
                });
                let timer = cx.background_executor().timer(CI_READ_TIMEOUT);
                // The deadline is judged on every wake, whether the read
                // answered or not.
                let (decision, checks) = match futures::future::select(read, timer).await {
                    Either::Left((answer, _)) => {
                        if let Ok(Ok(Some(seen))) = &answer {
                            base = Some(seen.base.clone());
                        }
                        ci_poll_decision(Some(answer), &pushed, since, has_workflows)
                    }
                    Either::Right(((), read)) => {
                        reading = Some((read, since));
                        ci_poll_decision(None, &pushed, pushed_at.elapsed(), has_workflows)
                    }
                };
                let (decision, failures) = if decision == CiDecision::Red {
                    let (cwd, failed, link) = (cwd.clone(), checks.clone(), link.clone());
                    let logs = cx.background_spawn(async move {
                        ci_poll_failures(&link, linked(&link, hardened), &cwd, &failed)
                    });
                    let timer = cx.background_executor().timer(CI_LOGS_TIMEOUT);
                    let text = match futures::future::select(logs, timer).await {
                        Either::Left((text, _)) => text,
                        Either::Right(_) => Ok(ci_failures_text(&checks, |_| Err(ci_logs_timed_out()))),
                    };
                    match text {
                        Ok(text) => {
                            let written = text.clone();
                            cx.background_spawn(async move {
                                let written = ::factory::write_stage_file(
                                    &dir.join("ci-failures.md"),
                                    written.as_bytes(),
                                );
                                if let Err(e) = written {
                                    log::warn!("could not write {}: {e}", dir.display());
                                }
                            })
                            .await;
                            (decision, Some(text))
                        }
                        // The link refused the logs: the run stops for it,
                        // and nothing is written.
                        Err(note) => (CiDecision::Stop(note), None),
                    }
                } else {
                    (decision, None)
                };
                let stacked = pr_stacked(item, base.as_deref(), default.as_deref());
                let polled = (decision, checks, failures, stacked);
                let waiting = view
                    .update_in(cx, |ws, window, cx| {
                        ws.factory_ci_polled(&run_id, attempt, polled, window, cx)
                    })
                    .unwrap_or(false);
                if !waiting {
                    break;
                }
                cx.background_executor().timer(CI_POLL).await;
            }
        })
        .detach();
    }

    /// Whether `run_id` still has the `attempts` it had when an app job
    /// started: a Stop and Retry meanwhile began a new attempt, which the
    /// job's late result must not end.
    pub(super) fn factory_on_attempts(&self, run_id: &str, attempts: usize) -> bool {
        self.factory
            .runs
            .get(run_id)
            .is_some_and(|l| l.run.attempts.len() == attempts)
    }

    /// Whether `run_id` is still running the `watch_ci` attempt a watcher
    /// started on (`attempt`: the attempt count then), here.
    fn factory_ci_live(&self, run_id: &str, attempt: usize) -> bool {
        self.factory.runs.get(run_id).is_some_and(|l| {
            l.held()
                && l.watching == Some(attempt)
                && l.run.attempts.len() == attempt
                && watching_ci(&l.run, &l.blueprint)
        })
    }

    /// The watch's push came back: note the commit and keep watching, or
    /// fail the run with git's error. `false`: stop watching.
    fn factory_ci_pushed(
        &mut self,
        run_id: &str,
        attempt: usize,
        pushed: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_ci_live(run_id, attempt) {
            return false;
        }
        match pushed {
            Ok(commit) => {
                if let Some(live) = self.factory.runs.get_mut(run_id) {
                    live.ci_watch = Some(CiWatch {
                        pushed: commit,
                        pushed_at: Instant::now(),
                    });
                }
                true
            }
            Err(reason) => {
                self.fail_factory_run(run_id, &reason, window, cx);
                false
            }
        }
    }

    /// What the next poll of a live watch needs: the pushed commit, when it
    /// was pushed, and the stage folder `ci-failures.md` goes in.
    fn factory_ci_target(&self, run_id: &str, attempt: usize) -> Option<(String, Instant, PathBuf)> {
        if !self.factory_ci_live(run_id, attempt) {
            return None;
        }
        let live = self.factory.runs.get(run_id)?;
        let watch = live.ci_watch.as_ref()?;
        let cur = live.run.current()?;
        let dir = ::factory::stage_dir(&live.cwd, &live.run.id, &cur.stage, cur.attempt);
        Some((watch.pushed.clone(), watch.pushed_at, dir))
    }

    /// Act on one poll of a live watch: keep waiting (`true`), or end the
    /// stage green or red with its outputs, or fail the run.
    fn factory_ci_polled(
        &mut self,
        run_id: &str,
        attempt: usize,
        (decision, checks, failures, stacked): (CiDecision, Vec<forge::CheckDetail>, Option<String>, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.factory_ci_live(run_id, attempt) {
            return false;
        }
        // A stacked PR ([`pr_stacked`]: based on the branch below, as gh
        // reads it), which CI may skip.
        let (outcome, no_ci) = match stacked_decision(decision, stacked) {
            CiDecision::Wait => return true,
            CiDecision::Green { no_ci } => ("green", no_ci),
            CiDecision::NoCiStacked => {
                let Some(watch) = self
                    .factory
                    .runs
                    .get_mut(run_id)
                    .and_then(|l| l.ci_watch.take())
                else {
                    return false;
                };
                let outputs = no_ci_stacked_outputs(&watch.pushed);
                self.finish_factory_job(run_id, Some("green"), Ok(outputs), window, cx);
                return false;
            }
            CiDecision::Red => ("red", false),
            CiDecision::Merged => {
                let commit = self
                    .factory
                    .runs
                    .get(run_id)
                    .and_then(|l| l.ci_watch.as_ref())
                    .map(|w| w.pushed.clone());
                self.factory_ci_merged(run_id, attempt, commit, checks, window, cx);
                return false;
            }
            CiDecision::Stop(reason) => {
                if let Some(live) = self.factory.runs.get_mut(run_id) {
                    live.ci_watch = None;
                }
                self.fail_factory_run(run_id, &reason, window, cx);
                return false;
            }
        };
        let Some(watch) = self
            .factory
            .runs
            .get_mut(run_id)
            .and_then(|l| l.ci_watch.take())
        else {
            return false;
        };
        let outputs = ci_outputs(outcome, &watch.pushed, &checks, failures.as_deref(), no_ci);
        self.finish_factory_job(run_id, Some(outcome), Ok(outputs), window, cx);
        false
    }

    /// A live watch found its PR merged (by hand), at a poll or before its
    /// push (`commit`: what it pushed, `None` then): the run ends here,
    /// completed ([`::factory::Run::foreman_end`]), with the PR recorded as
    /// merged and `checks` as last read. Nothing is pushed or marked ready,
    /// and an item's next item starts.
    fn factory_ci_merged(
        &mut self,
        run_id: &str,
        attempt: usize,
        commit: Option<String>,
        checks: Vec<forge::CheckDetail>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_ci_live(run_id, attempt) {
            return;
        }
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        live.ci_watch = None;
        let url = open_pr_url(&live.run, &live.blueprint).unwrap_or_default();
        let outputs = merged_outputs(&url, commit.as_deref(), &checks);
        let step = live.run.foreman_end(outputs, &now);
        self.save_factory_run(run_id, cx);
        self.set_note(format!("‘{task}’: {PR_MERGED_NOTE}, so the run ends here: {url}"));
        self.apply_factory_step(run_id, step, window, cx);
    }
}
