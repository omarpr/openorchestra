//! The "Start with the task" rule: when a new or restored task's
//! environments start, given how its setup went.

/// How the task's setup went, as far as the app knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupOutcome {
    /// No setup scripts at all, for the task or its members.
    NoSetup,
    /// Setup is running in its shell tab (no done file yet).
    Running,
    /// Setup exited with this status (from the done file).
    Exited(i32),
    /// The approval prompt was answered Don't run, or dismissed.
    Declined,
    /// Setup could not be typed into its shell tab.
    TypingFailed,
    /// A member's hooks could not be loaded, so the task's whole setup is
    /// not known (the load error is already on screen).
    ConfigError,
}

/// What to do about the switched-on members' environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoStart {
    /// Start each as if Start was pressed.
    StartNow,
    /// Keep waiting for setup.
    Wait,
    /// Start nothing; show the note, if any (none when an existing note
    /// already says what went wrong).
    Skip(Option<&'static str>),
}

/// The note when setup failed.
pub const SETUP_FAILED: &str = "environment not started: setup failed";
/// The note without tmux (and on Windows).
pub const NEEDS_TMUX: &str = "Environments need tmux";

/// The auto-start rule.
pub fn autostart_decision(setup: SetupOutcome, has_tmux: bool) -> AutoStart {
    if !has_tmux {
        return AutoStart::Skip(Some(NEEDS_TMUX));
    }
    match setup {
        SetupOutcome::NoSetup | SetupOutcome::Exited(0) => AutoStart::StartNow,
        SetupOutcome::Running => AutoStart::Wait,
        SetupOutcome::Exited(_) => AutoStart::Skip(Some(SETUP_FAILED)),
        SetupOutcome::Declined | SetupOutcome::TypingFailed | SetupOutcome::ConfigError => {
            AutoStart::Skip(None)
        }
    }
}

/// The status in a setup done file, `None` while it is not written whole.
pub fn parse_setup_exit(text: &str) -> Option<i32> {
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_exiting_zero_starts() {
        assert_eq!(autostart_decision(SetupOutcome::Exited(0), true), AutoStart::StartNow);
    }
    #[test]
    fn setup_failing_starts_nothing_and_says_so() {
        assert_eq!(autostart_decision(SetupOutcome::Exited(2), true), AutoStart::Skip(Some(SETUP_FAILED)));
    }
    #[test]
    fn no_setup_starts_right_away() {
        assert_eq!(autostart_decision(SetupOutcome::NoSetup, true), AutoStart::StartNow);
    }
    #[test]
    fn running_setup_is_waited_for() {
        assert_eq!(autostart_decision(SetupOutcome::Running, true), AutoStart::Wait);
    }
    #[test]
    fn declining_approval_starts_nothing() {
        assert_eq!(autostart_decision(SetupOutcome::Declined, true), AutoStart::Skip(None));
    }
    #[test]
    fn a_setup_that_could_not_be_typed_starts_nothing() {
        assert_eq!(autostart_decision(SetupOutcome::TypingFailed, true), AutoStart::Skip(None));
    }
    #[test]
    fn a_member_whose_hooks_did_not_load_starts_nothing() {
        assert_eq!(autostart_decision(SetupOutcome::ConfigError, true), AutoStart::Skip(None));
    }
    #[test]
    fn without_tmux_nothing_starts() {
        assert_eq!(autostart_decision(SetupOutcome::NoSetup, false), AutoStart::Skip(Some(NEEDS_TMUX)));
        assert_eq!(autostart_decision(SetupOutcome::Exited(0), false), AutoStart::Skip(Some(NEEDS_TMUX)));
    }
    #[test]
    fn the_done_file_is_read_once_whole() {
        assert_eq!(parse_setup_exit("0\n"), Some(0));
        assert_eq!(parse_setup_exit(" 3 "), Some(3));
        assert_eq!(parse_setup_exit(""), None);
        assert_eq!(parse_setup_exit("x"), None);
    }
}
