//! The cap on active factory runs and the queue behind it. Only a run in
//! `Running`, and not waiting on CI, takes a slot
//! ([`Run::counts_toward_cap`], by the run's own workflow); a run that
//! would launch an agent or a foreman job while the cap is full waits as
//! `Queued`, and the oldest queued run starts as soon as a slot frees.

use ::factory::{Blueprint, Run, RunState};

/// A run as the cap sees it: with the workflow it follows, which says
/// whether its running stage takes a slot.
pub(crate) type CapRun<'a> = (&'a Run, &'a Blueprint);

/// How many of `runs` take a slot.
fn taking_slots<'a>(runs: impl IntoIterator<Item = &'a CapRun<'a>>) -> usize {
    runs.into_iter().filter(|(r, bp)| r.counts_toward_cap(bp)).count()
}

/// The ids of the queued runs among `runs` to start now: oldest
/// `Queued.since` first (ties by id), while the runs that take a slot
/// number fewer than `cap`. A cap below 1 is taken as 1.
pub(crate) fn queue_next(runs: &[CapRun], cap: u32) -> Vec<String> {
    let free = (cap.max(1) as usize).saturating_sub(taking_slots(runs));
    let all: Vec<&Run> = runs.iter().map(|(r, _)| *r).collect();
    queue_order(&all).into_iter().take(free).collect()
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
    use crate::workspace::factory_board::tests::run;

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
        assert_eq!(queue_next(&with(&runs, &bp), 1), ["next"]);
        assert!(!cap_full(&with(&runs, &bp), "next", 1));
        // An agent implementing takes the one slot ...
        runs.push(at("agent", "implement"));
        assert!(queue_next(&with(&runs, &bp), 1).is_empty());
        assert!(cap_full(&with(&runs, &bp), "next", 1));
        // ... and only it: at a cap of 2 the queued run starts beside it
        // and the two CI waits.
        assert_eq!(queue_next(&with(&runs, &bp), 2), ["next"]);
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
        assert_eq!(queue_next(&refs, 1), Vec::<String>::new(), "the cap is full");
        assert_eq!(queue_next(&refs, 2), ["early"]);
        // Equal stamps go by id, so the order never depends on load order.
        assert_eq!(queue_next(&refs, 4), ["early", "mid-a", "mid-b"]);
        assert_eq!(queue_next(&refs, 9), ["early", "mid-a", "mid-b", "late"]);
        // A cap of 0 (a hand-edited prefs file) still lets one run.
        let idle: Vec<CapRun> = refs[1..].to_vec();
        assert_eq!(queue_next(&idle, 0), ["early"]);
        // Nothing queued, nothing to start.
        assert!(queue_next(&refs[..1], 3).is_empty());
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
        assert_eq!(queue_next(&refs, 2), ["next"]);
        assert!(!cap_full(&refs, "new", 2));
        assert!(cap_full(&refs, "new", 1));
        // A run is never counted against itself.
        assert!(!cap_full(&refs, "go", 1));
    }
}
