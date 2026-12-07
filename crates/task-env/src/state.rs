//! The state rule: what an environment shows, from its record and what the
//! app can see of its start script.

use crate::record::Outcome;
use crate::report::Report;

/// What an environment shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvState {
    /// No open record.
    Stopped,
    /// Start script running; no `url` yet and the port not answering.
    Starting,
    /// Start script running, with a `url` or an answering port.
    Running,
    /// Start script running, and its last report says `disconnected=1`.
    Disconnected,
    /// The stop copy is running.
    Stopping,
    /// Start exited non-zero, reported no `id`; the record is open.
    Failed,
    /// Start exited after `gone=1`; the record is closed.
    Ended,
    /// Open record, start not running, and something may be left.
    LeftRunning,
}

impl EnvState {
    /// The state's name in the app.
    pub fn label(self) -> &'static str {
        match self {
            EnvState::Stopped => "Stopped",
            EnvState::Starting => "Starting",
            EnvState::Running => "Running",
            EnvState::Disconnected => "Disconnected",
            EnvState::Stopping => "Stopping",
            EnvState::Failed => "Failed",
            EnvState::Ended => "Ended",
            EnvState::LeftRunning => "Left running",
        }
    }
}

/// Everything [`state`] looks at.
#[derive(Debug, Clone, Default)]
pub struct StateInput<'a> {
    /// The record is open.
    pub open: bool,
    /// For a closed record, how it closed.
    pub outcome: Option<Outcome>,
    /// The stop copy is running.
    pub stopping: bool,
    /// A Start or Redeploy is setting up the tab and the runner has not
    /// written its pid yet.
    pub launching: bool,
    /// The start script's runner is alive in its tab.
    pub runner_alive: bool,
    /// The runner's exit status, when it wrote one.
    pub exit: Option<i32>,
    pub report: Option<&'a Report>,
    /// Something accepts connections on the reserved port.
    pub port_answers: bool,
    /// The last stop failed or timed out.
    pub last_stop_failed: bool,
}

/// The state rule. The environment is running exactly while its start
/// script runs in the foreground of its tab.
pub fn state(i: &StateInput) -> EnvState {
    let report = i.report.cloned().unwrap_or_default();
    if i.stopping {
        return EnvState::Stopping;
    }
    if !i.open {
        return match i.outcome {
            Some(Outcome::Ended) => EnvState::Ended,
            _ => EnvState::Stopped,
        };
    }
    if i.runner_alive || i.launching {
        return if report.disconnected {
            EnvState::Disconnected
        } else if report.url.is_some() || i.port_answers {
            EnvState::Running
        } else {
            EnvState::Starting
        };
    }
    if i.last_stop_failed {
        return EnvState::LeftRunning;
    }
    match i.exit {
        Some(_) if report.gone => EnvState::Ended,
        Some(code) if code != 0 && report.id.is_none() => EnvState::Failed,
        // An id was reported, or start exited 0 without gone=1, or it never
        // wrote an exit status (tmux killed, a reboot, a crash).
        _ => EnvState::LeftRunning,
    }
}

/// The sidebar dot and rail badge color for a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Green,
    Amber,
    Red,
}

/// [`Mark`] for `state`; `None` for Stopped and Ended.
pub fn mark(state: EnvState) -> Option<Mark> {
    match state {
        EnvState::Running => Some(Mark::Green),
        EnvState::Starting | EnvState::Stopping | EnvState::Disconnected => Some(Mark::Amber),
        EnvState::Failed | EnvState::LeftRunning => Some(Mark::Red),
        EnvState::Stopped | EnvState::Ended => None,
    }
}

/// The worst mark among `states`: red over amber over green over none.
pub fn worst(states: impl IntoIterator<Item = EnvState>) -> Option<Mark> {
    states.into_iter().filter_map(mark).max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(f: impl FnOnce(&mut Report)) -> Report {
        let mut r = Report::default();
        f(&mut r);
        r
    }

    fn open() -> StateInput<'static> {
        StateInput { open: true, ..Default::default() }
    }

    #[test]
    fn stopped_is_no_open_record() {
        assert_eq!(state(&StateInput::default()), EnvState::Stopped);
        let closed = StateInput { outcome: Some(Outcome::Stopped), ..Default::default() };
        assert_eq!(state(&closed), EnvState::Stopped);
    }

    #[test]
    fn starting_is_running_start_without_a_link() {
        assert_eq!(state(&StateInput { runner_alive: true, ..open() }), EnvState::Starting);
        assert_eq!(state(&StateInput { launching: true, ..open() }), EnvState::Starting);
    }

    #[test]
    fn running_is_running_start_with_a_url_or_an_answering_port() {
        let r = report(|r| r.url = Some("http://x".into()));
        let with_url = StateInput { runner_alive: true, report: Some(&r), ..open() };
        assert_eq!(state(&with_url), EnvState::Running);
        let port = StateInput { runner_alive: true, port_answers: true, ..open() };
        assert_eq!(state(&port), EnvState::Running);
    }

    #[test]
    fn disconnected_is_a_running_start_that_reports_it() {
        let r = report(|r| {
            r.disconnected = true;
            r.url = Some("http://x".into());
        });
        let alive = StateInput { runner_alive: true, port_answers: true, report: Some(&r), ..open() };
        assert_eq!(state(&alive), EnvState::Disconnected, "over a url and an answering port");
        let launching = StateInput { launching: true, report: Some(&r), ..open() };
        assert_eq!(state(&launching), EnvState::Disconnected);
        // The stop copy running wins.
        let stopping = StateInput { stopping: true, runner_alive: true, report: Some(&r), ..open() };
        assert_eq!(state(&stopping), EnvState::Stopping);
        // With the runner dead it counts for nothing: the M1 rules apply.
        let id = report(|r| {
            r.disconnected = true;
            r.id = Some("oo-x@box".into());
        });
        assert_eq!(state(&StateInput { exit: Some(1), report: Some(&id), ..open() }), EnvState::LeftRunning);
        assert_eq!(state(&StateInput { report: Some(&id), ..open() }), EnvState::LeftRunning);
        assert_eq!(mark(EnvState::Disconnected), Some(Mark::Amber));
        assert_eq!(EnvState::Disconnected.label(), "Disconnected");
    }

    #[test]
    fn stopping_is_the_stop_copy_running() {
        let s = StateInput { stopping: true, runner_alive: true, ..open() };
        assert_eq!(state(&s), EnvState::Stopping);
    }

    #[test]
    fn failed_is_a_non_zero_exit_without_an_id() {
        assert_eq!(state(&StateInput { exit: Some(2), ..open() }), EnvState::Failed);
    }

    #[test]
    fn ended_is_gone_after_start_exited() {
        let r = report(|r| r.gone = true);
        assert_eq!(state(&StateInput { exit: Some(0), report: Some(&r), ..open() }), EnvState::Ended);
        let closed = StateInput { outcome: Some(Outcome::Ended), ..Default::default() };
        assert_eq!(state(&closed), EnvState::Ended);
        // gone=1 while start still runs changes nothing until it exits.
        let live = StateInput { runner_alive: true, report: Some(&r), ..open() };
        assert_eq!(state(&live), EnvState::Starting);
    }

    #[test]
    fn left_running_covers_every_way_something_may_be_left() {
        let id = report(|r| r.id = Some("vm-1".into()));
        // A start that failed after reporting an id.
        assert_eq!(state(&StateInput { exit: Some(1), report: Some(&id), ..open() }), EnvState::LeftRunning);
        // Exited 0 without gone=1.
        assert_eq!(state(&StateInput { exit: Some(0), ..open() }), EnvState::LeftRunning);
        // Never wrote an exit status (tmux server killed, reboot, crash).
        assert_eq!(state(&open()), EnvState::LeftRunning);
        // The last stop failed, even after a clean-looking exit.
        let failed_stop = StateInput { exit: Some(2), last_stop_failed: true, ..open() };
        assert_eq!(state(&failed_stop), EnvState::LeftRunning);
    }

    #[test]
    fn worst_is_red_over_amber_over_green() {
        use EnvState::*;
        assert_eq!(worst([Running, Starting]), Some(Mark::Amber));
        assert_eq!(worst([Running, LeftRunning, Stopping]), Some(Mark::Red));
        assert_eq!(worst([Running, Stopped]), Some(Mark::Green));
        assert_eq!(worst([Stopped, Ended]), None);
        assert_eq!(worst([]), None);
        assert_eq!(mark(Failed), Some(Mark::Red));
    }
}
