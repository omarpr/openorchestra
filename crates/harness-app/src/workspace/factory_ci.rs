//! The CI watch's decision: given the head commit the factory pushed and what
//! the forge reports for the PR, wait, call CI green or red, or stop the run.
//! Pure: no gpui, no clock, no network.

use std::time::Duration;

use forge::{CheckStatus, HeadChecks, PrState};

/// How long a pushed head may have no checks at all before the PR is taken
/// to have no CI.
pub(crate) const NO_CHECKS_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long after a push an all-passing set of checks must stand before it is
/// called green: a check from another workflow may register late.
pub(crate) const CI_SETTLE: Duration = Duration::from_secs(2 * 60);
/// How often the watch reads the PR's checks.
pub(crate) const CI_POLL: Duration = Duration::from_secs(30);
/// How long the watch waits for CI to finish before it gives up.
pub(crate) const CI_TIMEOUT: Duration = Duration::from_secs(120 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CiDecision {
    Wait,
    /// Every finished check passed (or was skipped); `no_ci` when there were
    /// no checks at all.
    Green { no_ci: bool },
    Red,
    Stop(String),
}

/// What to do now. `pushed` is the commit the factory pushed; `seen` is what
/// the forge last reported for the PR (`None`: no PR); `since_push` is how
/// long ago the push was.
pub(crate) fn ci_decision(
    pushed: &str,
    seen: Option<&HeadChecks>,
    since_push: Duration,
) -> CiDecision {
    let Some(seen) = seen else {
        return CiDecision::Stop("the PR was closed".to_string());
    };
    if matches!(seen.state, PrState::Closed | PrState::Merged) {
        return CiDecision::Stop("the PR was closed".to_string());
    }
    let wait = || {
        if since_push >= CI_TIMEOUT {
            CiDecision::Stop(format!(
                "CI still running after {} min",
                CI_TIMEOUT.as_secs() / 60
            ))
        } else {
            CiDecision::Wait
        }
    };
    // Results on another head are for a commit we did not push: not trusted.
    if seen.head != pushed {
        return wait();
    }
    if seen.checks.is_empty() {
        return if since_push >= NO_CHECKS_AFTER {
            CiDecision::Green { no_ci: true }
        } else {
            CiDecision::Wait
        };
    }
    if seen.checks.iter().any(|c| c.status == CheckStatus::Running) {
        return wait();
    }
    if seen.checks.iter().all(|c| c.status == CheckStatus::Skipped) {
        return CiDecision::Stop("CI skipped every check on the draft PR".to_string());
    }
    if seen.checks.iter().any(|c| c.status == CheckStatus::Fail) {
        return CiDecision::Red;
    }
    if since_push < CI_SETTLE {
        return CiDecision::Wait;
    }
    CiDecision::Green { no_ci: false }
}

/// The Actions run id in `https://github.com/<o>/<r>/actions/runs/<id>/…`.
pub(crate) fn actions_run_id(url: &str) -> Option<u64> {
    let (_, tail) = url.split_once("/actions/runs/")?;
    let id = tail.split(['/', '?', '#']).next()?;
    id.parse().ok()
}

/// The last `n` lines of `text`.
pub(crate) fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::CheckDetail;

    const MIN: Duration = Duration::from_secs(60);

    fn check(status: CheckStatus) -> CheckDetail {
        CheckDetail {
            name: "c".into(),
            status,
            url: None,
        }
    }

    fn seen(head: &str, state: PrState, checks: &[CheckStatus]) -> HeadChecks {
        HeadChecks {
            head: head.into(),
            state,
            checks: checks.iter().copied().map(check).collect(),
        }
    }

    fn open(checks: &[CheckStatus]) -> HeadChecks {
        seen("abc", PrState::Draft, checks)
    }

    #[test]
    fn old_head_results_are_not_trusted() {
        let s = seen("old", PrState::Draft, &[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&s), 10 * MIN), CiDecision::Wait);
    }

    #[test]
    fn no_checks_after_five_minutes_is_green() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[])), 5 * MIN),
            CiDecision::Green { no_ci: true }
        );
    }

    #[test]
    fn no_checks_before_five_minutes_waits() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[])), 4 * MIN),
            CiDecision::Wait
        );
    }

    #[test]
    fn only_skipped_checks_stop_the_run() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[CheckStatus::Skipped])), MIN),
            CiDecision::Stop("CI skipped every check on the draft PR".into())
        );
    }

    #[test]
    fn passed_and_skipped_is_green() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Pass, CheckStatus::Skipped])),
                2 * MIN
            ),
            CiDecision::Green { no_ci: false }
        );
    }

    #[test]
    fn green_waits_until_checks_settle() {
        let s = open(&[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&s), MIN), CiDecision::Wait);
        assert_eq!(
            ci_decision("abc", Some(&s), 2 * MIN),
            CiDecision::Green { no_ci: false }
        );
    }

    #[test]
    fn any_failure_after_all_finished_is_red() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Pass, CheckStatus::Fail])),
                MIN
            ),
            CiDecision::Red
        );
    }

    #[test]
    fn running_checks_wait_even_with_a_failure() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Fail, CheckStatus::Running])),
                MIN
            ),
            CiDecision::Wait
        );
    }

    #[test]
    fn a_closed_pr_stops_the_run() {
        let stop = CiDecision::Stop("the PR was closed".into());
        assert_eq!(ci_decision("abc", None, MIN), stop);
        for state in [PrState::Closed, PrState::Merged] {
            let s = seen("abc", state, &[CheckStatus::Pass]);
            assert_eq!(ci_decision("abc", Some(&s), MIN), stop);
        }
    }

    #[test]
    fn two_hours_of_waiting_stops_the_run() {
        let stop = CiDecision::Stop("CI still running after 120 min".into());
        let running = open(&[CheckStatus::Running]);
        assert_eq!(ci_decision("abc", Some(&running), 119 * MIN), CiDecision::Wait);
        assert_eq!(ci_decision("abc", Some(&running), 120 * MIN), stop);
        let old = seen("old", PrState::Draft, &[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&old), 120 * MIN), stop);
    }

    #[test]
    fn actions_run_id_reads_the_url() {
        assert_eq!(
            actions_run_id("https://github.com/o/r/actions/runs/12345/job/678"),
            Some(12345)
        );
        assert_eq!(
            actions_run_id("https://github.com/o/r/actions/runs/9"),
            Some(9)
        );
        assert_eq!(actions_run_id("https://ci.example/build/1"), None);
        assert_eq!(actions_run_id("https://github.com/o/r/actions/runs/x"), None);
    }

    #[test]
    fn tail_lines_keeps_the_last_n() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail_lines("a\nb", 200), "a\nb");
    }
}
