//! The cap on active factory runs and the queue behind it. Only a run in
//! `Running` takes a slot ([`Run::counts_toward_cap`]); a run that would
//! launch an agent or a foreman job while the cap is full waits as
//! `Queued`, and the oldest queued run starts as soon as a slot frees.

use ::factory::{Run, RunState};

/// The ids of the queued runs among `runs` to start now: oldest
/// `Queued.since` first (ties by id), while the runs in `Running` number
/// fewer than `cap`. A cap below 1 is taken as 1.
pub(crate) fn queue_next(runs: &[&Run], cap: u32) -> Vec<String> {
    let running = runs.iter().filter(|r| r.counts_toward_cap()).count();
    let free = (cap.max(1) as usize).saturating_sub(running);
    queue_order(runs).into_iter().take(free).collect()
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
pub(crate) fn cap_full(runs: &[&Run], run_id: &str, cap: u32) -> bool {
    let others = runs
        .iter()
        .filter(|r| r.id != run_id && r.counts_toward_cap())
        .count();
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

    #[test]
    fn queue_starts_the_oldest_while_below_the_cap() {
        let runs = [
            running("a"),
            queued("late", "1764150009"),
            queued("early", "1764150001"),
            queued("mid-b", "1764150005"),
            queued("mid-a", "1764150005"),
        ];
        let refs: Vec<&Run> = runs.iter().collect();
        assert_eq!(queue_next(&refs, 1), Vec::<String>::new(), "the cap is full");
        assert_eq!(queue_next(&refs, 2), ["early"]);
        // Equal stamps go by id, so the order never depends on load order.
        assert_eq!(queue_next(&refs, 4), ["early", "mid-a", "mid-b"]);
        assert_eq!(queue_next(&refs, 9), ["early", "mid-a", "mid-b", "late"]);
        // A cap of 0 (a hand-edited prefs file) still lets one run.
        let idle: Vec<&Run> = refs[1..].to_vec();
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
        let refs: Vec<&Run> = runs.iter().collect();
        // Only `go` takes a slot of the two.
        assert_eq!(queue_next(&refs, 2), ["next"]);
        assert!(!cap_full(&refs, "new", 2));
        assert!(cap_full(&refs, "new", 1));
        // A run is never counted against itself.
        assert!(!cap_full(&refs, "go", 1));
    }
}
