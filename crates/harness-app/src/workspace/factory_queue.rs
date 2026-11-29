//! The cap on active factory runs and the queue behind it. Only a run in
//! `Running`, and not waiting on CI, takes a slot
//! ([`Run::counts_toward_cap`], by the run's own workflow); a run that
//! would launch an agent or a foreman job while the cap is full waits as
//! `Queued`, and the oldest queued run starts as soon as a slot frees.
//! While an agent is held ([`held_agents`]), the queued runs whose next
//! stage runs on it stay in line, and those behind them may start.

use std::collections::HashSet;

use ::factory::{Blueprint, Run, RunState};

/// A run as the cap sees it: with the workflow it follows, which says
/// whether its running stage takes a slot.
pub(crate) type CapRun<'a> = (&'a Run, &'a Blueprint);

/// How many of `runs` take a slot.
fn taking_slots<'a>(runs: impl IntoIterator<Item = &'a CapRun<'a>>) -> usize {
    runs.into_iter().filter(|(r, bp)| r.counts_toward_cap(bp)).count()
}

/// How many slots under `cap` (below 1 taken as 1) are free among `runs`,
/// with `reserved` more taken: limited runs whose continue is on its way,
/// running again once it lands.
pub(crate) fn free_slots(runs: &[CapRun], cap: u32, reserved: usize) -> usize {
    (cap.max(1) as usize).saturating_sub(taking_slots(runs) + reserved)
}

/// The ids of the limited runs among `due` (each `(until, id)`: a run whose
/// limit is due, with when it reset) that may continue now: in order of
/// `until`, then id, as many as [`free_slots`] leaves. The rest stay
/// limited until a slot frees.
pub(crate) fn limit_continues(
    runs: &[CapRun],
    cap: u32,
    reserved: usize,
    due: &[(&str, &str)],
) -> Vec<String> {
    let mut due = due.to_vec();
    due.sort();
    due.into_iter()
        .take(free_slots(runs, cap, reserved))
        .map(|(_, id)| id.to_string())
        .collect()
}

/// The agents no queued run may start on now (as `AgentKind::as_str`
/// names them): one a run among `runs` waits out a usage limit on, or one
/// a run is parked on because it isn't signed in. The hold lasts as long
/// as that state: it ends once the run runs again, is retried, stopped or
/// failed, or its park clears.
pub(crate) fn held_agents(runs: &[&Run]) -> HashSet<String> {
    runs.iter()
        .filter_map(|r| match &r.state {
            RunState::Limited { agent, .. } => Some(agent.clone()),
            RunState::NeedsYou { .. } => r
                .parked_on
                .as_ref()
                .filter(|p| p.cause == "login")
                .map(|p| p.agent.clone()),
            _ => None,
        })
        .collect()
}

/// The ids of the queued runs among `runs` to start now: oldest
/// `Queued.since` first (ties by id), while the runs that take a slot
/// number fewer than `cap`, passing over each whose next stage runs on an
/// agent in `held` (`agent_of`: that agent; `None`, not known, is never
/// held). A cap below 1 is taken as 1.
pub(crate) fn queue_next(
    runs: &[CapRun],
    cap: u32,
    held: &HashSet<String>,
    agent_of: impl Fn(&Run, &Blueprint) -> Option<String>,
) -> Vec<String> {
    let free = free_slots(runs, cap, 0);
    let all: Vec<&Run> = runs.iter().map(|(r, _)| *r).collect();
    let is_held = |id: &str| {
        runs.iter()
            .find(|(r, _)| r.id == id)
            .and_then(|(r, bp)| agent_of(r, bp))
            .is_some_and(|agent| held.contains(&agent))
    };
    queue_order(&all)
        .into_iter()
        .filter(|id| !is_held(id))
        .take(free)
        .collect()
}

/// The ids of the queued runs among `runs` in line: oldest `Queued.since`
/// first, ties by id. The order [`queue_next`] starts them in, and the
/// Factory view's place in line.
pub(crate) fn queue_order(runs: &[&Run]) -> Vec<String> {
    let mut queued: Vec<(&str, &str)> = runs
        .iter()
        .filter_map(|r| match &r.state {
            RunState::Queued { since } => Some((since.as_str(), r.id.as_str())),
            _ => None,
        })
        .collect();
    queued.sort();
    queued.into_iter().map(|(_, id)| id.to_string()).collect()
}

/// Whether run `run_id` must wait for a slot before it launches: the
/// other runs among `runs` that take one already number `cap` or more.
pub(crate) fn cap_full(runs: &[CapRun], run_id: &str, cap: u32) -> bool {
    let others = taking_slots(runs.iter().filter(|(r, _)| r.id != run_id));
    others >= cap.max(1) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::factory::queued_agent;
    use crate::workspace::factory_board::tests::run;
    use agent_runtime::AgentKind;

    fn queued(id: &str, since: &str) -> Run {
        run(id, "1", RunState::Queued { since: since.into() })
    }

    fn running(id: &str) -> Run {
        run(id, "1", RunState::Running { stage: "spec".into() })
    }

    /// `runs`, each following `bp`, as the cap sees them.
    fn with<'a>(runs: &'a [Run], bp: &'a Blueprint) -> Vec<CapRun<'a>> {
        runs.iter().map(|r| (r, bp)).collect()
    }

    fn ready_pr() -> Blueprint {
        Blueprint::builtins()
            .into_iter()
            .find(|b| b.stage("monitor_ci").is_some())
            .unwrap()
    }

    fn at(id: &str, stage: &str) -> Run {
        run(id, "1", RunState::Running { stage: stage.into() })
    }

    /// The agent each test run's next stage runs on: a Codex task's for a
    /// task id starting `codex`, else Claude Code's.
    fn agent_of(r: &Run, bp: &Blueprint) -> Option<String> {
        let kind = if r.task_id.starts_with("codex") {
            AgentKind::Codex
        } else {
            AgentKind::ClaudeCode
        };
        queued_agent(r, bp, &kind)
    }

    fn on(task: &str, mut r: Run) -> Run {
        r.task_id = task.into();
        r
    }

    /// [`queue_next`] with no agent held.
    fn unheld(runs: &[CapRun], cap: u32) -> Vec<String> {
        queue_next(runs, cap, &HashSet::new(), |_, _| None)
    }

    fn next(runs: &[Run], bp: &Blueprint, cap: u32) -> Vec<String> {
        let all: Vec<&Run> = runs.iter().collect();
        queue_next(&with(runs, bp), cap, &held_agents(&all), agent_of)
    }

    #[test]
    fn limited_runs_continue_at_the_reset_only_into_free_slots() {
        let bp = Blueprint::builtin();
        let limited = |id: &str| {
            on(
                "claude",
                run(id, "1", RunState::Limited {
                    stage: "spec".into(),
                    agent: "claude-code".into(),
                    until: "2026-11-29T15:00:00Z".into(),
                }),
            )
        };
        let mut runs = vec![
            limited("c1"),
            limited("c2"),
            limited("c3"),
            on("codex-1", running("x1")),
            on("codex-2", running("x2")),
            on("codex-3", running("x3")),
        ];
        // Each due at the reset, with when its limit reset.
        let due = [
            ("2026-11-29T15:00:00Z", "c3"),
            ("2026-11-29T15:00:00Z", "c1"),
            ("2026-11-29T14:30:00Z", "c2"),
        ];
        // Cap 3, three Codex runs running: none continues.
        assert!(limit_continues(&with(&runs, &bp), 3, 0, &due).is_empty());
        // One finishes: the first by its reset, then id.
        runs[5].state = RunState::Completed;
        assert_eq!(limit_continues(&with(&runs, &bp), 3, 0, &due), ["c2"]);
        runs[4].state = RunState::Completed;
        assert_eq!(limit_continues(&with(&runs, &bp), 3, 0, &due), ["c2", "c1"]);
        // A continue on its way takes its slot already.
        assert_eq!(limit_continues(&with(&runs, &bp), 3, 1, &due[..2]), ["c1"]);
        assert_eq!(free_slots(&with(&runs, &bp), 3, 2), 0);
        // The limited runs themselves take none.
        assert_eq!(free_slots(&with(&runs[..3], &bp), 3, 0), 3);
    }

    #[test]
    fn a_limited_agent_holds_its_queued_runs_only() {
        let bp = Blueprint::builtin();
        let limited = RunState::Limited {
            stage: "spec".into(),
            agent: "codex".into(),
            until: "2026-11-29T15:00:00Z".into(),
        };
        let mut runs = vec![
            on("codex-a", run("limited", "1", limited.clone())),
            on("codex-b", queued("codex-next", "1764150001")),
            on("claude", queued("claude-next", "1764150002")),
            // Already running on Codex: the hold does not touch it.
            on("codex-c", running("codex-busy")),
        ];
        let all: Vec<&Run> = runs.iter().collect();
        assert_eq!(held_agents(&all), HashSet::from(["codex".to_string()]));
        // First in line, the Codex run stays queued; the Claude Code run
        // behind it takes the free slot.
        assert_eq!(next(&runs, &bp, 2), ["claude-next"]);
        assert_eq!(next(&runs, &bp, 9), ["claude-next"]);
        // The limited run takes no slot, the running one does.
        assert!(next(&runs, &bp, 1).is_empty());
        // A Claude Code task whose next stage runs on the other agent is
        // held too, and a Codex task's is not.
        let mut other = bp.clone();
        other.stages.get_mut(&other.start.clone()).unwrap().agent = Some("other".into());
        assert_eq!(next(&runs, &other, 9), ["codex-next"]);
        // The hold ends once the limited run runs again ...
        runs[0].state = RunState::Running { stage: "spec".into() };
        assert_eq!(next(&runs, &bp, 9), ["codex-next", "claude-next"]);
        // ... or is stopped ...
        runs[0].state = limited.clone();
        runs[0].stop(&bp, "2");
        assert_eq!(next(&runs, &bp, 9), ["codex-next", "claude-next"]);
        // ... or fails.
        runs[0].state = limited.clone();
        assert_eq!(next(&runs, &bp, 9), ["claude-next"]);
        runs[0].state = RunState::Failed {
            stage: "spec".into(),
            reason: "the agent gave up".into(),
        };
        assert_eq!(next(&runs, &bp, 9), ["codex-next", "claude-next"]);
    }

    #[test]
    fn a_held_agent_holds_no_foreman_stage() {
        let bp = ready_pr();
        let foreman = bp
            .stages
            .iter()
            .find(|(_, s)| bp.is_foreman(s))
            .map(|(name, _)| name.clone())
            .unwrap();
        let limited = RunState::Limited {
            stage: "implement".into(),
            agent: "codex".into(),
            until: "2026-11-29T15:00:00Z".into(),
        };
        // Queued on its foreman stage (it had begun it): no agent launches.
        let mut job = on("codex-b", queued("codex-job", "1764150001"));
        job.attempts
            .push(crate::workspace::factory_board::tests::attempt(&foreman, "1", None));
        let runs = vec![on("codex-a", run("limited", "1", limited)), job];
        assert_eq!(next(&runs, &bp, 9), ["codex-job"]);
    }

    #[test]
    fn a_login_park_holds_its_agent_too() {
        let bp = Blueprint::builtin();
        let (mut parked, _) = Run::start("parked", "codex-a", "x", &bp, Default::default(), "1");
        let note = "Codex isn't signed in on this Mac; sign in in its tab, then Retry";
        let login = ::factory::ParkedOn {
            cause: "login".into(),
            agent: "codex".into(),
        };
        parked.stalled_on(note, login, "2");
        let mut runs = vec![
            parked,
            on("codex-b", queued("codex-next", "1764150001")),
            on("claude", queued("claude-next", "1764150002")),
        ];
        assert_eq!(next(&runs, &bp, 9), ["claude-next"]);
        // A park on a prompt holds nothing: the agent is signed in.
        let mut prompt = runs.clone();
        prompt[0].parked_on.as_mut().unwrap().cause = "permission".into();
        assert_eq!(next(&prompt, &bp, 9), ["codex-next", "claude-next"]);
        // The hold ends when the park does: the run resumes or is retried.
        assert!(runs[0].resume_stalled());
        assert_eq!(next(&runs, &bp, 9), ["codex-next", "claude-next"]);
    }

    #[test]
    fn runs_waiting_on_ci_leave_their_slots_to_agents() {
        let bp = ready_pr();
        let mut runs = vec![
            at("ci-a", "monitor_ci"),
            at("ci-b", "monitor_ci"),
            queued("next", "1764150001"),
        ];
        // Two runs waiting on CI take no slot: at a cap of 1 the queued run
        // starts, and may launch.
        assert_eq!(unheld(&with(&runs, &bp), 1), ["next"]);
        assert!(!cap_full(&with(&runs, &bp), "next", 1));
        // An agent implementing takes the one slot ...
        runs.push(at("agent", "implement"));
        assert!(unheld(&with(&runs, &bp), 1).is_empty());
        assert!(cap_full(&with(&runs, &bp), "next", 1));
        // ... and only it: at a cap of 2 the queued run starts beside it
        // and the two CI waits.
        assert_eq!(unheld(&with(&runs, &bp), 2), ["next"]);
    }

    #[test]
    fn a_run_leaving_ci_for_an_agent_stage_is_gated() {
        let bp = ready_pr();
        let (mut watch, _) = Run::start("w", "t1", "x", &bp, Default::default(), "1");
        watch.state = RunState::Running {
            stage: "monitor_ci".into(),
        };
        let runs = vec![at("agent", "implement"), watch.clone()];
        // Waiting on CI, it holds no slot: the agent's launch is not held.
        assert!(!cap_full(&with(&runs, &bp), "agent", 1));
        // CI is red: the run routes to the agent that fixes it, whose
        // launch goes through the gate, and the cap of 1 is full.
        let outputs = [("outcome", "red"), ("commit", "abc")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
            .collect();
        let step = watch.foreman_done(&bp, Some("red"), outputs, "2");
        assert!(
            matches!(&step, ::factory::Step::Start { stage, .. } if stage == "ci_fixes"),
            "{step:?}"
        );
        let runs = vec![at("agent", "implement"), watch];
        assert!(cap_full(&with(&runs, &bp), "w", 1));
        // Once it fixes CI it takes a slot again.
        assert!(cap_full(&with(&runs, &bp), "agent", 1));
    }

    #[test]
    fn queue_starts_the_oldest_while_below_the_cap() {
        let runs = [
            running("a"),
            queued("late", "1764150009"),
            queued("early", "1764150001"),
            queued("mid-b", "1764150005"),
            queued("mid-a", "1764150005"),
        ];
        let bp = Blueprint::builtin();
        let refs = with(&runs, &bp);
        assert_eq!(unheld(&refs, 1), Vec::<String>::new(), "the cap is full");
        assert_eq!(unheld(&refs, 2), ["early"]);
        // Equal stamps go by id, so the order never depends on load order.
        assert_eq!(unheld(&refs, 4), ["early", "mid-a", "mid-b"]);
        assert_eq!(unheld(&refs, 9), ["early", "mid-a", "mid-b", "late"]);
        // A cap of 0 (a hand-edited prefs file) still lets one run.
        let idle: Vec<CapRun> = refs[1..].to_vec();
        assert_eq!(unheld(&idle, 0), ["early"]);
        // Nothing queued, nothing to start.
        assert!(unheld(&refs[..1], 3).is_empty());
    }

    #[test]
    fn waiting_runs_dont_take_a_slot() {
        let runs = [
            running("go"),
            run("ok", "1", RunState::AwaitingApproval { stage: "spec".into() }),
            run(
                "ask",
                "1",
                RunState::NeedsYou {
                    stage: "spec".into(),
                    question: "q".into(),
                },
            ),
            run("idea", "1", RunState::Split { items: 2 }),
            run("held", "1", RunState::Held { on: 1 }),
            run(
                "failed",
                "1",
                RunState::Failed {
                    stage: "spec".into(),
                    reason: "x".into(),
                },
            ),
            run("done", "1", RunState::Completed),
            queued("next", "1764150001"),
            queued("after", "1764150002"),
        ];
        let bp = Blueprint::builtin();
        let refs = with(&runs, &bp);
        // Only `go` takes a slot of the two.
        assert_eq!(unheld(&refs, 2), ["next"]);
        assert!(!cap_full(&refs, "new", 2));
        assert!(cap_full(&refs, "new", 1));
        // A run is never counted against itself.
        assert!(!cap_full(&refs, "go", 1));
    }
}
