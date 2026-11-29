//! Why a factory stage's agent stopped, read from its tab's screen.
//!
//! The agent's own state signal says whether it is working, waiting or
//! idle, but not why it stopped: it isn't signed in, it hit its usage limit,
//! or it is asking for permission or for trust in a folder. Each agent kind
//! has a table of the texts its CLI shows for these ([`screen_cause`]),
//! matched against the tab's visible text once it is normalised: lines
//! joined, box-drawing characters dropped, whitespace collapsed, case and
//! curly quotes folded.
//!
//! The tick only reads the screen of an agent that is not working (see
//! `tick_decision`), so a text quoted in a working agent's own output never
//! parks its run. [`ScreenWatch`] tells a running agent that has gone quiet
//! (no hook activity and no screen change) from one at work.

use std::time::{Duration, Instant};

use agent_runtime::{AgentKind, AgentState};
use chrono::{DateTime, Duration as ChronoDuration, NaiveTime, TimeZone, Utc};

/// How long a running agent may show no hook activity and no screen change
/// before its screen is read as if it had stopped.
pub(crate) const QUIET_AFTER: Duration = Duration::from_secs(10 * 60);

/// How long an agent may wait on something the table does not recognise
/// before its run parks.
pub(crate) const UNKNOWN_WAIT_PARK: Duration = Duration::from_secs(10 * 60);

/// How long a usage limit with no reset time on screen is waited out.
pub(crate) const LIMIT_NO_RESET_WAIT: Duration = Duration::from_secs(60 * 60);

/// How long past a usage limit's reset its run continues: the reset shown
/// is to the minute, and the agent's own clock may run a little behind.
pub(crate) const LIMIT_SLACK: Duration = Duration::from_secs(60);

/// How long a run whose limit is due waits for its tab's screen to be read
/// before it parks: nothing is typed into a screen that was not read.
pub(crate) const LIMIT_READ_WAIT: Duration = Duration::from_secs(2 * 60);

/// How long an agent that has not reported any state is given before its
/// screen is read: a reloaded run's status files are read when watching
/// starts, and a working agent must not be judged by its screen meanwhile.
pub(crate) const UNREPORTED_READ_AFTER: Duration = Duration::from_secs(10);

/// How long a waiting agent's screen must stay unchanged before what it
/// shows is taken as the prompt it waits on: a command it was allowed to
/// run keeps it "waiting" while its output scrolls.
pub(crate) const WAITING_SETTLE: Duration = Duration::from_secs(3);

/// Why a stage's agent stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopCause {
    /// It isn't signed in.
    Login,
    /// It hit its usage limit; `until` is the reset time the screen gave.
    Limit { until: Option<DateTime<Utc>> },
    /// It is asking for permission; `line` is the prompt's first line.
    Permission { line: String },
    /// It is asking whether a folder is trusted.
    Trust,
    /// It is waiting on something the table does not recognise.
    Unknown,
}

/// A [`StopCause`] without its data, for the tick's decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopKind {
    Login,
    Limit,
    Permission,
    Trust,
    Unknown,
}

impl StopCause {
    pub(crate) fn kind(&self) -> StopKind {
        match self {
            StopCause::Login => StopKind::Login,
            StopCause::Limit { .. } => StopKind::Limit,
            StopCause::Permission { .. } => StopKind::Permission,
            StopCause::Trust => StopKind::Trust,
            StopCause::Unknown => StopKind::Unknown,
        }
    }
}

/// The park note for a stage whose agent is not signed in. `agent` is its
/// display name.
pub(crate) fn login_note(agent: &str) -> String {
    format!("{agent} isn't signed in on this Mac; sign in in its tab, then Retry")
}

/// The park note for a stage whose agent asks for permission (or trust),
/// with the prompt's first line.
pub(crate) fn permission_note(stage: &str, line: &str) -> String {
    format!("{stage} stopped to ask for permission: {line}")
}

/// The park note for a stage whose agent waits on something unrecognised.
pub(crate) fn unknown_note(stage: &str) -> String {
    format!("{stage} is waiting on something openOrchestra doesn't recognise; check its tab")
}

/// The park note for a run whose agent is still at its usage limit after
/// waiting it out twice, or whose limit menu offers no way to wait. `agent`
/// is its display name. Parked, the run is under **Needs you**, which is
/// the copy's `Needs you · ` (its group and state pill).
pub(crate) fn limit_note(agent: &str) -> String {
    format!("{agent} is still at its usage limit")
}

/// The park note for a stage whose agent could not be typed into, with
/// why.
pub(crate) fn type_failed_note(stage: &str, error: &str) -> String {
    format!("couldn't type into the {stage} tab ({error}); open it and Retry")
}

/// One entry of an agent's table: `needles`, normalised, found in order,
/// each starting within `within` bytes after the end of the one before.
struct Entry {
    needles: &'static [&'static str],
    within: usize,
    cause: StopKind,
}

const fn entry(needles: &'static [&'static str], within: usize, cause: StopKind) -> Entry {
    Entry {
        needles,
        within,
        cause,
    }
}

/// Claude Code's texts, in the order they are tried. Limit and trust
/// screens are numbered menus too, so the generic permission menu is last.
/// Confirmed against the 2.1.332 binary's strings unless marked assumed.
const CLAUDE: &[Entry] = &[
    // "Login expired · Please run /login", "Not logged in · Please run
    // /login", "OAuth token revoked · Please run /login".
    entry(&["please run /login"], 0, StopKind::Login),
    // "Login expired · Run /login to sign in again, or …".
    entry(&["login expired", "/login"], 40, StopKind::Login),
    // "Not logged in · run /login".
    entry(&["not logged in", "run /login"], 8, StopKind::Login),
    // "You've hit your <5-hour/weekly/session> limit · resets 10:20am
    // (America/New_York)"; the live check showed "You've hit your limit".
    entry(&["you've hit your", "limit"], 24, StopKind::Limit),
    // Assumed (older wording): "5-hour limit reached ∙ resets 10:20am".
    entry(&["limit reached", "resets"], 8, StopKind::Limit),
    // "usage limit reached · … after it resets …"; assumed: "Claude usage
    // limit reached. Your limit will reset at 3pm (America/New_York)."
    entry(&["usage limit reached", "reset"], 60, StopKind::Limit),
    // The limit menu's option.
    entry(&["wait for limit to reset"], 0, StopKind::Limit),
    // "Quick safety check: Is this a project you created or one you
    // trust?", and for an added directory "… Is this a directory you
    // created or one you trust?".
    entry(&["you created or one you trust"], 0, StopKind::Trust),
    entry(&["yes, i trust this folder"], 0, StopKind::Trust),
    // Assumed (older wording): "Do you trust the files in this folder?".
    entry(
        &["do you trust the files in this folder"],
        0,
        StopKind::Trust,
    ),
    entry(
        &["allow this read outside the working directories?"],
        0,
        StopKind::Permission,
    ),
    entry(&["do you want to proceed?"], 0, StopKind::Permission),
    // The option every "Do you want to …?" prompt ends with.
    entry(
        &["no, and tell claude what to do differently"],
        0,
        StopKind::Permission,
    ),
    // Assumed: any numbered "1. Yes" menu with "Esc to cancel".
    entry(&["1. yes", "esc to cancel"], 600, StopKind::Permission),
];

/// Codex's texts, in the order they are tried. Confirmed against the 0.172.0
/// binary's strings unless marked assumed.
const CODEX: &[Entry] = &[
    // The sign-in screen: "1. Sign in with ChatGPT", "2. Sign in with
    // Device Code".
    entry(&["sign in with chatgpt"], 0, StopKind::Login),
    entry(&["finish signing in via your browser"], 0, StopKind::Login),
    entry(
        &["your access token could not be refreshed"],
        0,
        StopKind::Login,
    ),
    // "You’ve hit your usage limit." (a curly apostrophe, folded).
    entry(&["you've hit your usage limit"], 0, StopKind::Limit),
    // "Usage limit reached. You've reached your usage limit. …".
    entry(
        &["usage limit reached", "your usage limit"],
        24,
        StopKind::Limit,
    ),
    // "Trust this folder? Codex can read, edit, and run files here, …".
    entry(&["trust this folder?"], 0, StopKind::Trust),
    // "Welcome to Codex, OpenAI's command-line coding agent", above the
    // sign-in choices; after trust, which may share the header.
    entry(&["welcome to codex", "sign in"], 400, StopKind::Login),
    entry(
        &["would you like to run the following command?"],
        0,
        StopKind::Permission,
    ),
    entry(
        &["would you like to make the following edits?"],
        0,
        StopKind::Permission,
    ),
    entry(
        &["would you like to grant these permissions?"],
        0,
        StopKind::Permission,
    ),
    entry(
        &["do you want to approve network access to"],
        0,
        StopKind::Permission,
    ),
    // The approval options.
    entry(&["yes, just this once"], 0, StopKind::Permission),
    entry(&["yes, proceed"], 0, StopKind::Permission),
];

/// The table of `kind`; `None` for an agent with no known texts.
fn table(kind: &AgentKind) -> Option<&'static [Entry]> {
    match kind {
        AgentKind::ClaudeCode => Some(CLAUDE),
        AgentKind::Codex => Some(CODEX),
        _ => None,
    }
}

/// A screen's text, normalised for matching, with its lines kept for
/// reading a prompt's first line.
struct Screen {
    /// Each line cleaned (box drawing dropped, quotes folded, whitespace
    /// collapsed), in its own case.
    lines: Vec<String>,
    /// Whether the raw line is a horizontal rule: box drawing only.
    rules: Vec<bool>,
    /// The non-empty lines, lowercased and joined by one space.
    flat: String,
    /// Where each line starts in `flat`; an empty line starts where the
    /// next one does.
    starts: Vec<usize>,
}

/// Box drawing and block elements, which frame prompts.
fn is_frame(c: char) -> bool {
    ('\u{2500}'..='\u{259F}').contains(&c)
}

fn clean_line(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| match c {
            c if is_frame(c) => ' ',
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_rule(raw: &str) -> bool {
    let mut frames = 0;
    for c in raw.chars() {
        if is_frame(c) {
            frames += 1;
        } else if !c.is_whitespace() {
            return false;
        }
    }
    frames >= 3
}

impl Screen {
    fn new(text: &str) -> Screen {
        let mut screen = Screen {
            lines: Vec::new(),
            rules: Vec::new(),
            flat: String::new(),
            starts: Vec::new(),
        };
        for raw in text.lines() {
            let line = clean_line(raw);
            if !line.is_empty() && !screen.flat.is_empty() {
                screen.flat.push(' ');
            }
            screen.starts.push(screen.flat.len());
            screen.flat.push_str(&line.to_lowercase());
            screen.rules.push(is_rule(raw));
            screen.lines.push(line);
        }
        screen
    }

    /// Every place `e` matches in `flat`, top to bottom: the start of its
    /// first needle and the end of its last.
    fn find_all(&self, e: &Entry) -> Vec<(usize, usize)> {
        let Some((first, rest)) = e.needles.split_first() else {
            return Vec::new();
        };
        self.flat
            .match_indices(first)
            .filter_map(|(at, _)| {
                let mut end = at + first.len();
                rest.iter()
                    .all(|needle| match self.flat[end..].find(needle) {
                        Some(off) if off <= e.within => {
                            end += off + needle.len();
                            true
                        }
                        _ => false,
                    })
                    .then_some((at, end))
            })
            .collect()
    }

    /// The first of the screen's bottom [`BOTTOM_LINES`] lines, counted up
    /// from the last line with text: the rows below it are a pane's blank
    /// ones.
    fn bottom_start(&self) -> usize {
        let last = self.lines.iter().rposition(|l| !l.is_empty()).unwrap_or(0);
        last.saturating_sub(BOTTOM_LINES - 1)
    }

    /// The reset time of a limit whose text matched on line `anchor`: the
    /// bottom-most line from 15 lines above it down that gives one (joined
    /// with the next, for a time the terminal wrapped). A limit menu's
    /// option sits below its message and the "Resets …" hint, and an older
    /// limit message above is passed over for the newer one below.
    fn reset_near(&self, anchor: usize, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let last = self.lines.len().checked_sub(1)?;
        (anchor.saturating_sub(15)..=last).rev().find_map(|i| {
            let next = self.lines.get(i + 1).map_or("", String::as_str);
            parse_reset(&format!("{} {next}", self.lines[i]), now)
        })
    }

    /// The line `flat` offset `at` falls on.
    fn line_at(&self, at: usize) -> usize {
        self.starts
            .partition_point(|&s| s <= at)
            .saturating_sub(1)
            .min(self.lines.len().saturating_sub(1))
    }

    /// The first line of the prompt whose text matched on line `anchor`:
    /// its question (the nearest line at or above ending in `?`), then for
    /// a framed prompt the first line under the rule above it.
    fn prompt_line(&self, anchor: usize, framed: bool) -> String {
        let question = (anchor.saturating_sub(15)..=anchor)
            .rev()
            .find(|&i| self.lines[i].ends_with('?'))
            .unwrap_or(anchor);
        let heading = framed
            .then(|| {
                let rule = (question.saturating_sub(20)..question)
                    .rev()
                    .find(|&i| self.rules[i])?;
                (rule + 1..=question).find(|&i| !self.lines[i].is_empty())
            })
            .flatten()
            .unwrap_or(question);
        let line = self.lines[heading].trim_end_matches(':').trim();
        truncate(line, 120)
    }
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", s[..at].trim_end()),
        None => s.to_string(),
    }
}

/// How many times each entry of an agent's table shows on a screen, in
/// table order.
pub(crate) type Counts = Vec<usize>;

/// How many times each entry of `kind`'s table shows on `screen`; empty for
/// an agent with no table.
pub(crate) fn screen_counts(kind: &AgentKind, screen: &str) -> Counts {
    let s = Screen::new(screen);
    table(kind)
        .unwrap_or_default()
        .iter()
        .map(|e| s.find_all(e).len())
        .collect()
}

/// How many lines at the bottom of a screen a login or a limit text is
/// looked for in. Permission and trust menus sit at the bottom anyway.
const BOTTOM_LINES: usize = 15;

/// The bottom-most match of `kind`'s table on `screen`, table order
/// breaking a tie on one line: the newest text is the lowest. An entry
/// shown no more times than its `baseline` count (lines that were on screen
/// when the run was last parked or resumed) is stale and skipped, and so is
/// a login or limit text whose newest match ends above the bottom
/// [`BOTTOM_LINES`] lines. The counts stay those of the whole screen.
fn bottom_match(
    kind: &AgentKind,
    screen: &Screen,
    baseline: Option<&[usize]>,
) -> Option<(&'static Entry, usize)> {
    let mut best: Option<(usize, &'static Entry, usize)> = None;
    let bottom = screen.bottom_start();
    for (i, e) in table(kind)?.iter().enumerate() {
        let all = screen.find_all(e);
        let stale = baseline.and_then(|b| b.get(i)).copied().unwrap_or(0);
        let Some(&(at, end)) = all.last().filter(|_| all.len() > stale) else {
            continue;
        };
        // A login or a limit the agent shows sits at the bottom; one
        // higher up is quoted in its own output.
        let at_bottom = screen.line_at(end.saturating_sub(1)) >= bottom;
        if matches!(e.cause, StopKind::Login | StopKind::Limit) && !at_bottom {
            continue;
        }
        let line = screen.line_at(at);
        if best.is_none_or(|(l, _, _)| line > l) {
            best = Some((line, e, at));
        }
    }
    best.map(|(_, e, at)| (e, at))
}

/// Why `kind`'s agent, showing `screen`, stopped; `None` when its table
/// matches nothing (or it has none). A limit's reset time is read from the
/// text from the bottom-most limit message on, relative to `now`.
// The tick reads past stale lines with `screen_cause_since`.
#[allow(dead_code)]
pub(crate) fn screen_cause(
    kind: &AgentKind,
    screen: &str,
    now: DateTime<Utc>,
) -> Option<StopCause> {
    screen_cause_since(kind, screen, now, None)
}

/// [`screen_cause`], skipping the matches `baseline` counts as stale.
pub(crate) fn screen_cause_since(
    kind: &AgentKind,
    screen: &str,
    now: DateTime<Utc>,
    baseline: Option<&[usize]>,
) -> Option<StopCause> {
    let s = Screen::new(screen);
    let (e, at) = bottom_match(kind, &s, baseline)?;
    Some(match e.cause {
        StopKind::Login => StopCause::Login,
        StopKind::Limit => StopCause::Limit {
            until: s.reset_near(s.line_at(at), now),
        },
        StopKind::Trust => StopCause::Trust,
        StopKind::Permission => StopCause::Permission {
            line: s.prompt_line(s.line_at(at), *kind == AgentKind::ClaudeCode),
        },
        StopKind::Unknown => StopCause::Unknown,
    })
}

/// The first line of the permission or trust prompt `kind`'s agent shows
/// on `screen` (skipping what `baseline` counts as stale); `None` when the
/// table finds neither there.
pub(crate) fn prompt_line(
    kind: &AgentKind,
    screen: &str,
    baseline: Option<&[usize]>,
) -> Option<String> {
    let s = Screen::new(screen);
    let (e, at) = bottom_match(kind, &s, baseline)?;
    matches!(e.cause, StopKind::Permission | StopKind::Trust)
        .then(|| s.prompt_line(s.line_at(at), *kind == AgentKind::ClaudeCode))
}

/// What a limited agent's screen shows when its limit is due, which says
/// how the run continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResetScreen {
    /// The limit is shown as a numbered menu, and this option waits or
    /// continues: its number is typed.
    Pick(u32),
    /// The limit is shown as a numbered menu, and no option waits or
    /// continues (they upgrade, switch or buy extra usage): nothing is
    /// typed, and the run parks.
    NoFit,
    /// The agent shows something else it stopped on, below the limit: a
    /// login, a permission or a trust prompt. Nothing is typed; the run
    /// parks on it.
    Stopped(StopCause),
    /// No menu: `continue` is typed, as a nudge is.
    Plain,
    /// Nothing the table knows, the limit gone too: `continue` is typed
    /// only into an agent that is not working (or waiting) again.
    Unmatched,
}

/// Whether a limit menu's option `text` waits for the limit or continues
/// after it, rather than upgrading, switching model or buying usage.
fn waits_out_the_limit(text: &str) -> bool {
    let text = text.to_lowercase();
    (text.contains("wait") || text.contains("continue"))
        && !["upgrade", "switch", "extra usage"]
            .iter()
            .any(|no| text.contains(no))
}

/// A numbered menu option, `1. Switch to another model` (a cleaned line,
/// with or without the cursor before it): its number and its text.
fn menu_option(line: &str) -> Option<(u32, &str)> {
    let line = line.trim_start_matches(['❯', '>', '›', '▶', '→', '*', '●', '○', ' ']);
    let (n, rest) = number(line)?;
    let text = rest
        .strip_prefix(['.', ')'])?
        .strip_prefix(' ')?
        .trim();
    (!text.is_empty()).then_some((n, text))
}

impl Screen {
    /// The options of the numbered menu the limit text on line `anchor`
    /// belongs to: the run of option lines through `anchor`, or else the
    /// first one starting within a few lines below it. A numbered list
    /// above the limit (the agent's own output) is never its menu. Empty
    /// when it has none.
    fn limit_menu(&self, anchor: usize) -> Vec<(u32, &str)> {
        let is_option = |i: usize| self.lines.get(i).and_then(|l| menu_option(l));
        let first = if is_option(anchor).is_some() {
            (0..=anchor)
                .rev()
                .take_while(|&i| is_option(i).is_some())
                .last()
                .unwrap_or(anchor)
        } else {
            match (anchor + 1..=anchor + 6).find(|&i| is_option(i).is_some()) {
                Some(i) => i,
                None => return Vec::new(),
            }
        };
        (first..self.lines.len()).map_while(is_option).collect()
    }
}

/// What `kind`'s agent, at its usage limit, shows on `screen` now that the
/// limit is due (see [`ResetScreen`]). The limit's own lines were stale
/// from the moment it was seen, so the menu is read past `baseline`; a
/// newer prompt below it is read with it.
pub(crate) fn reset_screen(
    kind: &AgentKind,
    screen: &str,
    now: DateTime<Utc>,
    baseline: Option<&[usize]>,
) -> ResetScreen {
    let s = Screen::new(screen);
    match bottom_match(kind, &s, None) {
        Some((e, at)) if e.cause == StopKind::Limit => {
            let menu = s.limit_menu(s.line_at(at));
            if menu.is_empty() {
                return ResetScreen::Plain;
            }
            menu.iter()
                .find(|(_, text)| waits_out_the_limit(text))
                .map_or(ResetScreen::NoFit, |(n, _)| ResetScreen::Pick(*n))
        }
        _ => match screen_cause_since(kind, screen, now, baseline) {
            Some(c) if c.kind() != StopKind::Limit => ResetScreen::Stopped(c),
            _ => ResetScreen::Unmatched,
        },
    }
}

/// When a usage limit shown in `text` resets, relative to `now`: a time of
/// day ("resets 10:20am", "resets 10:20am (America/New_York)", "try again
/// at 3:05 PM"), or a span ("in 3 hours", "in 45 minutes", "in 3 hours 12
/// minutes"). A time of day is read in this Mac's zone. One that passed
/// under an hour ago was read late, and is now; an older one is tomorrow's.
/// `None` for a dated reset ("resets Aug 8"), and for a zone named after the
/// time that is not this Mac's: the caller's default wait applies.
pub(crate) fn parse_reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let zone = iana_time_zone::get_timezone().ok();
    parse_reset_zoned(text, now, &chrono::Local, zone.as_deref())
}

/// [`parse_reset`] in zone `tz`, whose IANA name is `zone` (when known).
/// A time naming another zone, or any zone when `zone` is unknown, gives
/// `None`.
pub(crate) fn parse_reset_zoned<Tz: TimeZone>(
    text: &str,
    now: DateTime<Utc>,
    tz: &Tz,
    zone: Option<&str>,
) -> Option<DateTime<Utc>> {
    let flat = Screen::new(text).flat;
    const CLOCK: &[&str] = &["resets at ", "reset at ", "resets ", "try again at "];
    for key in CLOCK {
        for (at, _) in flat.match_indices(key) {
            if let Some((time, rest)) = clock_at(&flat[at + key.len()..]) {
                if let Some(named) = named_zone(rest)
                    && zone.is_none_or(|z| !z.eq_ignore_ascii_case(named))
                {
                    return None;
                }
                return next_at(time, now, tz);
            }
        }
    }
    for (at, _) in flat.match_indices("in ") {
        let word_start = at == 0 || flat[..at].ends_with(' ');
        if word_start && let Some(span) = span_at(&flat[at + 3..]) {
            return Some(now + span);
        }
    }
    None
}

/// A parenthesised zone at the start of `s` (` (america/new_york)`).
fn named_zone(s: &str) -> Option<&str> {
    let inner = s.trim_start_matches(' ').strip_prefix('(')?;
    let zone = &inner[..inner.find(')')?];
    let named = zone.contains('/') || zone.eq_ignore_ascii_case("utc");
    (named && !zone.contains(' ')).then_some(zone)
}

/// How long ago a time of day may have passed and still be the reset just
/// shown, read a little late.
const LATE_READ: ChronoDuration = ChronoDuration::hours(1);

/// When `time` in `tz` next comes after `now`: `now` itself when it last
/// came under [`LATE_READ`] ago (yesterday's too, read just past midnight),
/// else its next coming, today's or tomorrow's. A day on which the time
/// does not exist (a daylight-saving gap) is skipped.
fn next_at<Tz: TimeZone>(time: NaiveTime, now: DateTime<Utc>, tz: &Tz) -> Option<DateTime<Utc>> {
    let today = now.with_timezone(tz).date_naive();
    let tomorrow = today.succ_opt();
    let days = [
        today.pred_opt(),
        Some(today),
        tomorrow,
        tomorrow.and_then(|d| d.succ_opt()),
    ];
    for date in days {
        let Some(at) = date.and_then(|d| tz.from_local_datetime(&d.and_time(time)).earliest())
        else {
            continue;
        };
        let at = at.with_timezone(&Utc);
        if at > now {
            return Some(at);
        }
        if now - at < LATE_READ {
            return Some(now);
        }
    }
    None
}

/// The leading digits of `s` as a number, and the rest.
fn number(s: &str) -> Option<(u32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 || end > 4 {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

/// Whether `s` starts a new word: it is empty or starts with neither a
/// letter nor a digit.
fn word_ends(s: &str) -> bool {
    !s.starts_with(|c: char| c.is_alphanumeric())
}

/// A time of day at the start of `s` (`10:20am`, `10am`, `3:05 pm`, or a
/// 24-hour `15:05`), and the text after it.
fn clock_at(s: &str) -> Option<(NaiveTime, &str)> {
    let (hour, rest) = number(s)?;
    let (minute, rest) = match rest.strip_prefix(':') {
        Some(r) => {
            let (m, r2) = number(r)?;
            (r.len() - r2.len() == 2).then_some((Some(m), r2))?
        }
        None => (None, rest),
    };
    let spaced = rest.trim_start_matches(' ');
    let meridiem = ["am", "pm", "a.m.", "p.m."]
        .iter()
        .find(|m| spaced.starts_with(**m) && word_ends(&spaced[m.len()..]));
    let (hour, after) = match meridiem {
        Some(m) => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            let hour = (hour % 12) + if m.starts_with('p') { 12 } else { 0 };
            (hour, &spaced[m.len()..])
        }
        // A bare number is no time ("resets 8 aug"); a 24-hour one has
        // minutes.
        None if minute.is_some() && word_ends(rest) => (hour, rest),
        None => return None,
    };
    Some((
        NaiveTime::from_hms_opt(hour, minute.unwrap_or(0), 0)?,
        after,
    ))
}

/// A span at the start of `s`: one or more `<n> <unit>` (days, hours,
/// minutes, seconds, or `h`/`m`), joined by spaces, commas or "and".
fn span_at(s: &str) -> Option<ChronoDuration> {
    const UNITS: &[(&str, i64)] = &[
        ("days", 86_400),
        ("day", 86_400),
        ("hours", 3_600),
        ("hour", 3_600),
        ("hrs", 3_600),
        ("hr", 3_600),
        ("h", 3_600),
        ("minutes", 60),
        ("minute", 60),
        ("mins", 60),
        ("min", 60),
        ("m", 60),
        ("seconds", 1),
        ("second", 1),
        ("secs", 1),
        ("sec", 1),
        ("s", 1),
    ];
    let mut rest = s;
    let mut total = 0i64;
    let mut parts = 0;
    while let Some((n, after)) = number(rest) {
        let after = after.trim_start_matches(' ');
        let Some((unit, secs)) = UNITS
            .iter()
            .find(|(u, _)| after.starts_with(u) && word_ends(&after[u.len()..]))
        else {
            break;
        };
        total += i64::from(n) * secs;
        parts += 1;
        rest = after[unit.len()..].trim_start_matches([' ', ',']);
        rest = rest.strip_prefix("and ").unwrap_or(rest);
    }
    (parts > 0).then(|| ChronoDuration::seconds(total))
}

/// One read of a tab's screen: its text, when it was taken (a
/// `capture-pane` lands a little after it was asked for, and is used for
/// several ticks), and its table [`Counts`].
pub(crate) struct ScreenRead<'a> {
    pub(crate) text: &'a str,
    pub(crate) at: Instant,
    pub(crate) counts: Counts,
}

/// What the tick has seen of a stage's agent and its screen. Not saved:
/// after a restart its clocks start again.
#[derive(Debug, Default)]
pub(crate) struct ScreenWatch {
    /// The tab these clocks are for; another one starts them again.
    tab: Option<u64>,
    /// The agent record's last change, as the conductor stamped it.
    signal_at: Option<Instant>,
    /// A hash of the visible text last read. An unreadable tick keeps it:
    /// the same screen read again is no change.
    hash: Option<u64>,
    /// Since neither the record nor a readable screen changed. An
    /// unreadable screen stops neither clock.
    still_since: Option<Instant>,
    /// The first and the latest distinct read showing the current screen:
    /// how long it is known to have held still. `None` while unreadable.
    seen: Option<(Instant, Instant)>,
    /// Since the agent was seen waiting with this same screen: Claude Code
    /// keeps "waiting" through a command it was allowed to run (no hook
    /// fires until its next tool), so a screen change starts it again. An
    /// unreadable screen does not stop it. `None` while not waiting.
    waiting_since: Option<Instant>,
    /// The current screen differs from the one read before it (a first
    /// read, with none before, is no change).
    moved: bool,
    /// The table counts of the last readable screen.
    counts: Option<Counts>,
    /// The counts taken when the run was last parked, resumed or continued:
    /// only a match beyond them is new. Never lowered as lines scroll off:
    /// a blank grid from a just-built view, or a resize that brings history
    /// back, would make stale lines new again. So a new message the same as
    /// one that scrolled off is not recognised; it falls to the unknown
    /// park or the nudge.
    baseline: Option<Counts>,
    /// Take the first readable screen's counts as the baseline, read while
    /// the agent reports working: the run was loaded at startup, and its
    /// tab may still show lines from before (a park and resume, a limit and
    /// continue). Not while it waits, idles or has not reported: then the
    /// screen may be the live prompt or login the run should park on.
    seed: bool,
    /// The run was parked by its screen, with the record's stamp then: its
    /// agent is back only once the record changes after it.
    pub(crate) parked_on: Option<Option<Instant>>,
    /// The last `capture-pane` of the tab: `(tab, text, when it was asked
    /// for)`; no text when it failed.
    pub(crate) captured: Option<(u64, Option<String>, Instant)>,
    /// A `capture-pane` is running.
    pub(crate) capturing: bool,
}

/// A stable hash of a screen's text.
fn screen_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

impl ScreenWatch {
    /// One tick's look at tab `tab`: its agent's `state`, its record's
    /// stamp `signal_at`, and its screen (`None`: not readable).
    pub(crate) fn observe(
        &mut self,
        tab: u64,
        state: Option<AgentState>,
        signal_at: Option<Instant>,
        read: Option<ScreenRead<'_>>,
        now: Instant,
    ) {
        if self.tab != Some(tab) {
            *self = ScreenWatch {
                tab: Some(tab),
                capturing: self.capturing,
                // A loaded run's first tab is the one it had; a new one is
                // fresh.
                seed: self.seed && self.tab.is_none(),
                ..ScreenWatch::default()
            };
        }
        let hash = read.as_ref().map(|r| screen_hash(r.text));
        let changed = hash.is_some() && hash != self.hash;
        if changed || signal_at != self.signal_at || self.still_since.is_none() {
            self.still_since = Some(now);
        }
        self.seen = match (&read, self.seen) {
            (None, _) => None,
            (Some(r), Some((first, _))) if !changed => Some((first, r.at.max(first))),
            (Some(r), _) => {
                // A screen read before, and now another: it moved.
                self.moved = changed && self.hash.is_some();
                Some((r.at, r.at))
            }
        };
        self.waiting_since = match (state, self.waiting_since) {
            (Some(AgentState::Waiting), Some(_)) if changed => Some(now),
            (Some(AgentState::Waiting), since) => since.or(Some(now)),
            _ => None,
        };
        if let Some(r) = read {
            if self.seed && self.baseline.is_none() && state == Some(AgentState::Running) {
                self.baseline = Some(r.counts.clone());
            }
            self.counts = Some(r.counts);
            self.hash = hash;
        }
        self.signal_at = signal_at;
    }

    /// How long neither the record nor a readable screen has changed.
    pub(crate) fn quiet_for(&self, now: Instant) -> Option<Duration> {
        self.still_since.map(|at| now.saturating_duration_since(at))
    }

    /// How long the agent has been waiting (on the same screen, while it
    /// could be read).
    pub(crate) fn waiting_for(&self, now: Instant) -> Option<Duration> {
        self.waiting_since
            .map(|at| now.saturating_duration_since(at))
    }

    /// How long distinct reads have shown the current screen unchanged;
    /// `None` while it cannot be read.
    pub(crate) fn still_for(&self) -> Option<Duration> {
        self.seen
            .map(|(first, last)| last.saturating_duration_since(first))
    }

    /// Whether the current screen was seen to change from the one read
    /// before it: with [`Self::still_for`] under [`WAITING_SETTLE`], it is
    /// moving. A first read (after a restart, a resume or a new tab) is not
    /// known to have moved.
    pub(crate) fn moved(&self) -> bool {
        self.moved
    }

    /// A `capture-pane` of the tab is asked for now; when, to stamp its
    /// read with.
    pub(crate) fn capture_started(&mut self) -> Instant {
        self.capturing = true;
        Instant::now()
    }

    /// The `capture-pane` of tab `tab` asked for at `asked` landed with
    /// `text` (`None`: it failed); `current`: the run is still on that
    /// tab's attempt, else it is dropped. The read is stamped when it was
    /// asked for, not when it landed: one asked for before a key was sent
    /// may show nothing of it.
    pub(crate) fn capture_landed(&mut self, tab: u64, text: Option<String>, asked: Instant, current: bool) {
        self.capturing = false;
        self.captured = current.then_some((tab, text, asked));
    }

    /// The watch of a run loaded at startup: its tab's first readable
    /// screen is taken as stale.
    pub(crate) fn loaded() -> ScreenWatch {
        ScreenWatch {
            seed: true,
            ..ScreenWatch::default()
        }
    }

    /// The counts of matches that are stale (see [`ScreenWatch::rebaseline`]).
    pub(crate) fn baseline(&self) -> Option<&[usize]> {
        self.baseline.as_deref()
    }

    /// Take what the screen shows now as stale: only a match beyond it
    /// counts. Done at every screen park and resume, and at a continue
    /// after a usage limit.
    pub(crate) fn rebaseline(&mut self) {
        self.baseline = self.counts.clone();
        // Nothing read yet: the first screen read while it works is.
        self.seed |= self.counts.is_none();
    }

    /// The run was parked by its screen: remember the record's stamp, and
    /// take the screen as stale.
    pub(crate) fn parked(&mut self) {
        self.parked_on = Some(self.signal_at);
        self.rebaseline();
    }

    /// The run is running again: its clocks start over, and what is on
    /// screen now is stale.
    pub(crate) fn resumed(&mut self) {
        self.parked_on = None;
        self.still_since = None;
        self.seen = None;
        self.hash = None;
        self.waiting_since = None;
        self.rebaseline();
    }

    /// Whether a stalled run's agent, whose record was last stamped
    /// `signal_at`, is back from a park by its screen: its record changed
    /// since. `screen_parked`: the run's saved marker says it was parked by
    /// its screen. After a restart there is no stamp yet: the first one
    /// seen is taken as the park's, so a Codex that still says "running"
    /// at its prompt is not taken as back. A run not parked by its screen
    /// needs nothing.
    pub(crate) fn back_from_park(
        &mut self,
        screen_parked: bool,
        signal_at: Option<Instant>,
    ) -> bool {
        match self.parked_on {
            Some(at) => signal_at > at,
            None if screen_parked => {
                if signal_at.is_some() {
                    self.parked_on = Some(signal_at);
                }
                false
            }
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn now() -> DateTime<Utc> {
        // 09:00 in a UTC−5 zone.
        "2026-11-29T14:00:00Z".parse().unwrap()
    }

    fn cause(kind: &AgentKind, screen: &str) -> Option<StopCause> {
        screen_cause(kind, screen, now())
    }

    fn claude(screen: &str) -> Option<StopCause> {
        cause(&AgentKind::ClaudeCode, screen)
    }

    fn codex(screen: &str) -> Option<StopCause> {
        cause(&AgentKind::Codex, screen)
    }

    fn limit(c: Option<StopCause>) -> bool {
        matches!(c, Some(StopCause::Limit { .. }))
    }

    fn line(c: Option<StopCause>) -> String {
        match c {
            Some(StopCause::Permission { line }) => line,
            other => panic!("not a permission prompt: {other:?}"),
        }
    }

    // Claude Code's prompt box and footer, around a transcript line.
    fn claude_turn(message: &str) -> String {
        format!(
            "> carry on with the stage\n  ⎿  {message}\n\n╭──────────────────────────╮\n│ >                        │\n╰──────────────────────────╯\n  ? for shortcuts"
        )
    }

    #[test]
    fn claude_login_expired() {
        assert_eq!(
            claude(&claude_turn("Login expired · Please run /login")),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn claude_not_logged_in() {
        assert_eq!(
            claude(&claude_turn("Not logged in · Please run /login")),
            Some(StopCause::Login)
        );
        assert_eq!(
            claude(&claude_turn("Not logged in · run /login")),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn claude_login_expired_run_login() {
        assert_eq!(
            claude(&claude_turn(
                "Login expired · Run /login to sign in again, or re-authenticate your Anthropic profile"
            )),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn claude_hit_your_limit() {
        let c = claude(&claude_turn(
            "You've hit your limit · resets 10:20am (America/New_York)",
        ));
        assert!(limit(c.clone()), "{c:?}");
        let c = claude(&claude_turn(
            "You've hit your 5-hour limit · resets 10:20am",
        ));
        assert!(limit(c.clone()), "{c:?}");
        // A curly apostrophe, as some terminals render it.
        assert!(limit(claude(&claude_turn("You’ve hit your weekly limit"))));
    }

    #[test]
    fn claude_limit_reached_resets() {
        assert!(limit(claude(&claude_turn(
            "5-hour limit reached ∙ resets 10:20am"
        ))));
    }

    #[test]
    fn claude_usage_limit_reached() {
        assert!(limit(claude(&claude_turn(
            "Claude usage limit reached. Your limit will reset at 3pm (America/New_York)."
        ))));
    }

    #[test]
    fn claude_limit_menu() {
        let screen = "  What do you want to do?\n\n  ❯ 1. Switch to another model\n    2. Wait for limit to reset  Resets 3pm\n\n  Esc to cancel";
        assert_eq!(
            claude(screen),
            Some(StopCause::Limit {
                until: parse_reset("resets 3pm", now())
            })
        );
        // The hint on a line above the option the match anchored on.
        let screen = "  ⎿  You've hit your session limit · resets 3pm\n\n  What do you want to do?\n\n  ❯ 1. Switch to another model\n    2. Wait for limit to reset\n\n  Esc to cancel";
        assert_eq!(
            claude(screen),
            Some(StopCause::Limit {
                until: parse_reset("resets 3pm", now())
            })
        );
    }

    #[test]
    fn a_limit_menu_picks_the_wait_option() {
        let claude = AgentKind::ClaudeCode;
        let reset = |screen: &str| reset_screen(&claude, screen, now(), None);
        // Claude's limit menu: the wait option, by its number on screen,
        // never the switch above it.
        let menu = "  ⎿  You've hit your session limit · resets 3pm\n\n  What do you want to do?\n\n  ❯ 1. Switch to another model\n    2. Wait for limit to reset\n\n  Esc to cancel";
        assert_eq!(reset(menu), ResetScreen::Pick(2));
        // The menu without the message above it.
        let menu = "  What do you want to do?\n\n  ❯ 1. Switch to another model\n    2. Wait for limit to reset  Resets 3pm\n\n  Esc to cancel";
        assert_eq!(reset(menu), ResetScreen::Pick(2));
        // A continue option, under the message, below an upgrade.
        let menu = "  You've hit your limit · resets 3pm\n  ❯ 1. Upgrade your plan\n    2. Continue once the limit resets\n";
        assert_eq!(reset(menu), ResetScreen::Pick(2));
        // Waiting with extra usage is buying it: no option fits.
        let menu = "  You've hit your limit · resets 3pm\n  ❯ 1. Upgrade to Max\n    2. Wait less with extra usage\n    3. Switch to another model\n";
        assert_eq!(reset(menu), ResetScreen::NoFit);
        // A plain message has no menu: `continue` is typed.
        assert_eq!(
            reset(&claude_turn("You've hit your limit · resets 3pm")),
            ResetScreen::Plain
        );
        // The agent's own numbered list above the message is no menu.
        let list = claude_turn(
            "Done so far:\n     1. Wait for the build\n     2. Continue with the tests\n  ⎿  You've hit your limit · resets 3pm",
        );
        assert_eq!(reset(&list), ResetScreen::Plain);
        // A prompt below the limit is what the agent stopped on since.
        let prompt = "  ⎿  You've hit your limit · resets 3pm\n Bash command\n   rm -rf build\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)";
        assert!(matches!(
            reset(prompt),
            ResetScreen::Stopped(StopCause::Permission { .. })
        ));
        // Codex shows no menu at its limit.
        assert_eq!(
            reset_screen(
                &AgentKind::Codex,
                "■ You've hit your usage limit. Try again at 3:05 PM.",
                now(),
                None
            ),
            ResetScreen::Plain
        );
        assert_eq!(limit_note("Codex"), "Codex is still at its usage limit");
        // The limit gone from the screen (the agent was continued, and has
        // written past it): nothing it knows.
        assert_eq!(reset(&claude_turn("Edited 3 files")), ResetScreen::Unmatched);
        let scrolled = format!("  ⎿  You've hit your limit · resets 3pm\n{}", claude_turn(&output(20)));
        assert_eq!(reset(&scrolled), ResetScreen::Unmatched);
    }

    #[test]
    fn claude_project_trust() {
        let screen = "────────────────────────────────────────\n Accessing workspace:\n\n /Users/me/repo/.worktrees/t1\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not, take a moment to review what's in this folder first.\n\n ❯ 1. Yes, I trust this folder\n   2. No, exit\n\n Enter to confirm · Esc to cancel";
        assert_eq!(claude(screen), Some(StopCause::Trust));
        assert_eq!(
            prompt_line(&AgentKind::ClaudeCode, screen, None).as_deref(),
            Some("Accessing workspace")
        );
    }

    #[test]
    fn claude_trust_options() {
        // Only the options on screen (the question scrolled off a short one).
        let screen =
            " ❯ 1. Yes, I trust this folder\n   2. No, exit\n\n Enter to confirm · Esc to cancel";
        assert_eq!(claude(screen), Some(StopCause::Trust));
    }

    #[test]
    fn claude_added_directory_trust() {
        let screen = "────────────────────────────────────────\n Adding a new directory:\n\n /Users/me/repo/.worktrees/t1\n\n This session hasn't worked here before. Is this a directory you created or one you trust?\n\n ❯ 1. No, exit\n   2. Yes, add it\n";
        assert_eq!(claude(screen), Some(StopCause::Trust));
        assert_eq!(
            prompt_line(&AgentKind::ClaudeCode, screen, None).as_deref(),
            Some("Adding a new directory")
        );
    }

    #[test]
    fn claude_trust_the_files() {
        let screen = "╭────────────────────────────╮\n│ Do you trust the files in this folder? │\n│ ❯ 1. Yes, proceed │\n│   2. No, exit     │\n╰────────────────────────────╯";
        assert_eq!(claude(screen), Some(StopCause::Trust));
    }

    #[test]
    fn claude_read_outside_the_working_directories() {
        let screen = "● Reading the shared config\n\n──────────────────────────────────────────────\n Read outside the working directories\n\n   /Users/me/.config/tool/config.toml\n\n Allow this read outside the working directories?\n ❯ 1. Yes, and keep allowing reads outside the working directories\n   2. No, and block reads outside the working directories\n   3. No, and ask again next time\n   4. Yes, but ask again next time\n\n Esc to cancel · Tab to amend";
        assert_eq!(line(claude(screen)), "Read outside the working directories");
    }

    #[test]
    fn claude_do_you_want_to_proceed() {
        let screen = "──────────────────────────────────────────────\n Bash command\n\n   git push origin feat/x\n   Push the branch\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for git push commands in /Users/me/repo\n   3. No, and tell Claude what to do differently (esc)";
        assert_eq!(line(claude(screen)), "Bash command");
    }

    #[test]
    fn claude_tell_claude_what_to_do_differently() {
        // No rule above it: the question is the first line.
        let screen = " Do you want to make this edit to main.rs?\n ❯ 1. Yes\n   2. Yes, allow all edits during this session (shift+tab)\n   3. No, and tell Claude what to do differently (esc)";
        assert_eq!(
            line(claude(screen)),
            "Do you want to make this edit to main.rs?"
        );
    }

    #[test]
    fn claude_numbered_menu_with_esc_to_cancel() {
        let screen = " Fetch\n\n   https://example.com\n\n Do you want to allow Claude to fetch this content?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel";
        assert_eq!(
            line(claude(screen)),
            "Do you want to allow Claude to fetch this content?"
        );
    }

    #[test]
    fn a_wrapped_and_boxed_prompt_still_matches() {
        // The terminal wrapped the question; a box frames it.
        let screen = "│ Allow this read outside the working │\n│ directories?                         │\n│ ❯ 1. Yes                             │";
        assert!(matches!(claude(screen), Some(StopCause::Permission { .. })));
    }

    /// `lines` lines of an agent's own output, numbered.
    fn output(lines: usize) -> String {
        (1..=lines)
            .map(|i| format!("  wrote line {i} of the report"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_login_or_limit_quoted_above_the_bottom_lines_parks_nothing() {
        // The agent's own message quotes the texts; 15 lines of its output
        // and its prompt box follow.
        for quoted in [
            "Login expired · Please run /login",
            "You've hit your limit · resets 3pm",
        ] {
            let screen = format!("  ⎿  {quoted}\n{}", claude_turn(&output(15)));
            assert_eq!(claude(&screen), None, "{quoted}");
        }
        let screen = format!(
            "  The doc says: You've hit your usage limit. Sign in with ChatGPT to continue.\n{}\n› Ask Codex to do anything\n  ? for shortcuts",
            output(15)
        );
        assert_eq!(codex(&screen), None);
        // In the bottom lines they still match.
        let screen = format!("  ⎿  Login expired · Please run /login\n{}", claude_turn(&output(4)));
        assert_eq!(claude(&screen), Some(StopCause::Login));
        // A permission prompt is matched wherever it is.
        let screen = format!(
            "│ Allow this read outside the working directories? │\n{}",
            output(30)
        );
        assert!(matches!(claude(&screen), Some(StopCause::Permission { .. })));
    }

    #[test]
    fn a_sign_in_screen_on_a_tall_empty_pane_still_matches() {
        // Codex draws it at the top of a fresh pane; the rows below are
        // blank, and the bottom lines count up from the last one with text.
        let screen = format!(
            "  >_ Welcome to Codex, OpenAI's command-line coding agent\n\n› 1. Sign in from another device with a one-time code{}",
            "\n".repeat(40)
        );
        assert_eq!(codex(&screen), Some(StopCause::Login));
        let screen = format!("{}{}", claude_turn("Login expired · Please run /login"), "\n   ".repeat(40));
        assert_eq!(claude(&screen), Some(StopCause::Login));
    }

    #[test]
    fn codex_sign_in_with_chatgpt() {
        let screen = "  >_ Welcome to Codex, OpenAI's command-line coding agent\n\n  Sign in with ChatGPT to use Codex as part of your paid plan\n  or connect an API key for usage-based billing\n\n  Choose how you want to use Codex.\n\n› 1. Sign in with ChatGPT\n  2. Sign in with Device Code\n  3. Use an OpenAI API key";
        assert_eq!(codex(screen), Some(StopCause::Login));
    }

    #[test]
    fn codex_finish_signing_in() {
        assert_eq!(
            codex(
                "  Finish signing in via your browser\n\n  If the link doesn't open automatically, press c to copy it"
            ),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn codex_access_token_not_refreshed() {
        assert_eq!(
            codex("■ Your access token could not be refreshed. Please log out and sign in again."),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn codex_welcome_to_codex() {
        assert_eq!(
            codex(
                "  >_ Welcome to Codex, OpenAI's command-line coding agent\n\n› 1. Sign in from another device with a one-time code"
            ),
            Some(StopCause::Login)
        );
        // The banner alone (a signed-in session may show it) is no sign-in.
        assert_eq!(
            codex("  >_ Welcome to Codex, OpenAI's command-line coding agent"),
            None
        );
    }

    #[test]
    fn codex_hit_your_usage_limit() {
        let c = codex(
            "■ You’ve hit your usage limit. Upgrade to Plus to continue using Codex (https://chatgpt.com/explore/plus), or try again at 3:05 PM.",
        );
        assert_eq!(
            c,
            Some(StopCause::Limit {
                until: parse_reset("try again at 3:05 PM.", now())
            })
        );
        assert!(limit(codex(
            "■ You've hit your usage limit. Try again in 3 hours 12 minutes."
        )));
    }

    #[test]
    fn codex_usage_limit_reached() {
        assert!(limit(codex(
            "■ Usage limit reached. You've reached your usage limit. Increase your limits to continue using codex."
        )));
    }

    #[test]
    fn codex_trust_this_folder() {
        let screen = "  >_ Welcome to Codex, OpenAI's command-line coding agent\n\n  Trust this folder? Codex can read, edit, and run files here, subject to your permission settings.\n\n› 1. Yes, continue\n  2. No, quit";
        assert_eq!(codex(screen), Some(StopCause::Trust));
    }

    #[test]
    fn codex_run_the_following_command() {
        let screen = "  Would you like to run the following command?\n\n  Reason: push the branch\n\n  $ git push origin feat/x\n\n› 1. Yes, proceed (y)\n  2. Yes, and don't ask again for this command in this session (p)\n  3. No, and tell Codex what to do differently (esc)";
        assert_eq!(
            line(codex(screen)),
            "Would you like to run the following command?"
        );
    }

    #[test]
    fn codex_make_the_following_edits() {
        let screen = "  Would you like to make the following edits?\n\n  src/main.rs (+2 -1)\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)";
        assert_eq!(
            line(codex(screen)),
            "Would you like to make the following edits?"
        );
    }

    #[test]
    fn codex_grant_these_permissions() {
        assert_eq!(
            line(codex(
                "  Would you like to grant these permissions?\n› 1. Yes, just this once"
            )),
            "Would you like to grant these permissions?"
        );
    }

    #[test]
    fn codex_approve_network_access() {
        assert_eq!(
            line(codex(
                "  Do you want to approve network access to \"registry.npmjs.org\"?\n› 1. Yes, just this once"
            )),
            "Do you want to approve network access to \"registry.npmjs.org\"?"
        );
    }

    #[test]
    fn codex_approval_options() {
        assert!(matches!(
            codex("› 1. Yes, just this once\n  2. No"),
            Some(StopCause::Permission { .. })
        ));
        assert!(matches!(
            codex("› 1. Yes, proceed (y)\n  2. No"),
            Some(StopCause::Permission { .. })
        ));
    }

    #[test]
    fn a_claude_text_never_matches_a_codex_tab() {
        assert_eq!(
            codex(&claude_turn("Login expired · Please run /login")),
            None
        );
        assert_eq!(
            codex("Quick safety check: Is this a project you created or one you trust?"),
            None
        );
        assert_eq!(claude("› 1. Sign in with ChatGPT"), None);
        assert_eq!(
            cause(&AgentKind::Pi, "Login expired · Please run /login"),
            None
        );
    }

    #[test]
    fn a_stale_login_above_a_live_permission_prompt_parks_as_permission() {
        let screen = format!(
            "{}\n● Signed in, carrying on\n\n──────────────────────────────\n Bash command\n\n   cargo test\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)",
            "  ⎿  Login expired · Please run /login"
        );
        assert_eq!(line(claude(&screen)), "Bash command");
    }

    #[test]
    fn an_old_limit_above_a_new_one_uses_the_new_time() {
        let screen = "  ⎿  You've hit your limit · resets 8am\n> carry on\n  ⎿  You've hit your limit · resets 3pm\n\n╭────╮\n│ >  │\n╰────╯";
        assert_eq!(
            claude(screen),
            Some(StopCause::Limit {
                until: parse_reset("resets 3pm", now())
            })
        );
    }

    #[test]
    fn a_working_screen_matches_nothing() {
        assert_eq!(claude(&claude_turn("Edited src/main.rs")), None);
        assert_eq!(codex("• Working (12s • esc to interrupt)"), None);
    }

    fn reset(text: &str) -> Option<DateTime<Utc>> {
        let tz = FixedOffset::west_opt(5 * 3600).unwrap();
        parse_reset_zoned(text, now(), &tz, Some("America/New_York"))
    }

    fn at(stamp: &str) -> Option<DateTime<Utc>> {
        Some(stamp.parse().unwrap())
    }

    #[test]
    fn parse_reset_forms() {
        // A time of day, with or without its zone, read in this Mac's zone.
        assert_eq!(
            reset("resets 10:20am (America/New_York)"),
            at("2026-11-29T15:20:00Z")
        );
        assert_eq!(
            reset("You've hit your limit · resets 10:20am"),
            at("2026-11-29T15:20:00Z")
        );
        assert_eq!(reset("resets 3pm"), at("2026-11-29T20:00:00Z"));
        assert_eq!(
            reset("Your limit will reset at 3pm (America/New_York)."),
            at("2026-11-29T20:00:00Z")
        );
        assert_eq!(
            reset("or try again at 3:05 PM."),
            at("2026-11-29T20:05:00Z")
        );
        assert_eq!(reset("resets 12pm"), at("2026-11-29T17:00:00Z"));
        // One already past is tomorrow's.
        assert_eq!(reset("resets 8am"), at("2026-11-30T13:00:00Z"));
        // Read late (under an hour ago): due now.
        assert_eq!(reset("resets 9:00am"), Some(now()));
        assert_eq!(reset("resets 12am"), at("2026-11-30T05:00:00Z"));
        // A span.
        assert_eq!(reset("in 3 hours"), at("2026-11-29T17:00:00Z"));
        assert_eq!(reset("in 45 minutes"), at("2026-11-29T14:45:00Z"));
        assert_eq!(
            reset("Try again in 3 hours 12 minutes."),
            at("2026-11-29T17:12:00Z")
        );
        assert_eq!(reset("resets in 1h 30m"), at("2026-11-29T15:30:00Z"));
        // No reset time, or a dated one.
        assert_eq!(reset("You've hit your usage limit."), None);
        assert_eq!(reset("resets Aug 8"), None);
        assert_eq!(reset("resets 8 Aug"), None);
        assert_eq!(reset("resets 13pm"), None);
        assert_eq!(reset("checked in 3 files"), None);
        // A zone that is not this Mac's: no reading, so the default applies.
        assert_eq!(reset("resets 10:20am (Europe/Paris)"), None);
        assert_eq!(
            reset("resets 10:20am (america/new_york)"),
            at("2026-11-29T15:20:00Z")
        );
        let tz = FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(
            parse_reset_zoned("resets 10:20am (America/New_York)", now(), &tz, None),
            None,
            "this Mac's zone unknown"
        );
        assert_eq!(
            parse_reset_zoned("resets 10:20am", now(), &tz, None),
            at("2026-11-29T15:20:00Z"),
            "no zone named"
        );
    }

    #[test]
    fn a_reset_read_late_is_now_and_an_older_one_is_tomorrow() {
        // 09:00 local: 8:30am passed half an hour ago, so the reset is due.
        assert_eq!(reset("resets 8:30am"), Some(now()));
        assert_eq!(reset("resets 9:00am"), Some(now()));
        // An hour or more ago: tomorrow's.
        assert_eq!(reset("resets 8am"), at("2026-11-30T13:00:00Z"));
    }

    #[test]
    fn a_reset_read_just_past_midnight_is_now() {
        // 00:10 local; 11:50pm was twenty minutes ago, yesterday.
        let tz = FixedOffset::west_opt(5 * 3600).unwrap();
        let ten_past: DateTime<Utc> = "2026-11-29T05:10:00Z".parse().unwrap();
        let read = |t| parse_reset_zoned(t, ten_past, &tz, None);
        assert_eq!(read("resets 11:50pm"), Some(ten_past));
        // Yesterday's 10pm is over two hours past: tonight's.
        assert_eq!(read("resets 10pm"), at("2026-11-30T03:00:00Z"));
        // Still to come today.
        assert_eq!(read("resets 1am"), at("2026-11-29T06:00:00Z"));
    }

    /// UTC−5, with no 02:00–02:59 on 2026-11-29 (a made-up spring-forward).
    #[derive(Debug, Clone, Copy)]
    struct Gap;

    impl TimeZone for Gap {
        type Offset = FixedOffset;
        fn from_offset(_: &FixedOffset) -> Gap {
            Gap
        }
        fn offset_from_local_date(
            &self,
            _: &chrono::NaiveDate,
        ) -> chrono::LocalResult<FixedOffset> {
            chrono::LocalResult::Single(FixedOffset::west_opt(5 * 3600).unwrap())
        }
        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<FixedOffset> {
            use chrono::Timelike;
            let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
            if local.date() == day && local.hour() == 2 {
                chrono::LocalResult::None
            } else {
                chrono::LocalResult::Single(FixedOffset::west_opt(5 * 3600).unwrap())
            }
        }
        fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> FixedOffset {
            FixedOffset::west_opt(5 * 3600).unwrap()
        }
        fn offset_from_utc_datetime(&self, _: &chrono::NaiveDateTime) -> FixedOffset {
            FixedOffset::west_opt(5 * 3600).unwrap()
        }
    }

    #[test]
    fn a_reset_in_a_dst_gap_tries_the_next_day() {
        // 00:00 local on the day 02:30 does not exist.
        let midnight: DateTime<Utc> = "2026-11-29T05:00:00Z".parse().unwrap();
        assert_eq!(
            parse_reset_zoned("resets 2:30am", midnight, &Gap, None),
            at("2026-11-30T07:30:00Z")
        );
    }

    /// A read of `text` at `at`, with no table counts.
    fn rd(text: &str, at: Instant) -> Option<ScreenRead<'_>> {
        Some(ScreenRead {
            text,
            at,
            counts: Vec::new(),
        })
    }

    #[test]
    fn a_screen_watch_goes_quiet_only_with_no_hook_or_screen_change() {
        let t0 = Instant::now();
        let min = |m: u64| Duration::from_secs(m * 60);
        let running = Some(AgentState::Running);
        let mut w = ScreenWatch::default();
        w.observe(7, running, Some(t0), rd("working", t0), t0);
        w.observe(
            7,
            running,
            Some(t0),
            rd("working", t0 + min(9)),
            t0 + min(9),
        );
        assert_eq!(w.quiet_for(t0 + min(9)), Some(min(9)));
        // Hook activity starts it over.
        let hook = t0 + min(9);
        w.observe(
            7,
            running,
            Some(hook),
            rd("working", t0 + min(9)),
            t0 + min(9),
        );
        assert_eq!(w.quiet_for(t0 + min(12)), Some(min(3)));
        // So does a screen change.
        let t12 = t0 + min(12);
        w.observe(7, running, Some(hook), rd("working · 12m", t12), t12);
        assert_eq!(w.quiet_for(t12), Some(Duration::ZERO));
        // Another tab starts every clock again.
        w.observe(8, running, Some(hook), rd("x", t0 + min(40)), t0 + min(40));
        assert_eq!(w.quiet_for(t0 + min(40)), Some(Duration::ZERO));
    }

    #[test]
    fn an_unreadable_screen_stops_neither_clock() {
        let t0 = Instant::now();
        let min = |m: u64| Duration::from_secs(m * 60);
        let mut w = ScreenWatch::default();
        // Scrolled back, in copy mode, or no view: a quiet agent still goes
        // quiet on its hooks alone.
        w.observe(1, Some(AgentState::Running), Some(t0), rd("a", t0), t0);
        w.observe(1, Some(AgentState::Running), Some(t0), None, t0 + min(10));
        assert_eq!(w.quiet_for(t0 + min(10)), Some(min(10)));
        assert_eq!(w.still_for(), None);
        // The same screen readable again is no change.
        w.observe(
            1,
            Some(AgentState::Running),
            Some(t0),
            rd("a", t0 + min(11)),
            t0 + min(11),
        );
        assert_eq!(w.quiet_for(t0 + min(11)), Some(min(11)));
        // A waiting agent's wait goes on too.
        let mut w = ScreenWatch::default();
        let waiting = Some(AgentState::Waiting);
        w.observe(1, waiting, None, rd("menu", t0), t0);
        w.observe(1, waiting, None, None, t0 + min(10));
        assert_eq!(w.waiting_for(t0 + min(10)), Some(min(10)));
    }

    #[test]
    fn a_screen_watch_times_a_wait() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut w = ScreenWatch::default();
        w.observe(1, Some(AgentState::Waiting), None, rd("menu", t0), t0);
        w.observe(
            1,
            Some(AgentState::Waiting),
            None,
            rd("menu", t0 + s(300)),
            t0 + s(300),
        );
        assert_eq!(w.waiting_for(t0 + s(300)), Some(s(300)));
        w.observe(1, Some(AgentState::Running), None, None, t0 + s(301));
        assert_eq!(w.waiting_for(t0 + s(301)), None);
    }

    #[test]
    fn a_waiting_clock_runs_only_on_a_still_screen() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let waiting = Some(AgentState::Waiting);
        let mut w = ScreenWatch::default();
        // An allowed command's output scrolls while the record says waiting.
        w.observe(1, waiting, Some(t0), rd("output 1", t0), t0);
        w.observe(1, waiting, Some(t0), rd("output 2", t0 + s(1)), t0 + s(1));
        w.observe(1, waiting, Some(t0), rd("output 3", t0 + s(2)), t0 + s(2));
        assert_eq!(w.waiting_for(t0 + s(2)), Some(Duration::ZERO));
        assert_eq!(w.still_for(), Some(Duration::ZERO));
        // A prompt stays put.
        w.observe(1, waiting, Some(t0), rd("output 3", t0 + s(60)), t0 + s(60));
        assert_eq!(w.waiting_for(t0 + s(60)), Some(s(58)));
        assert_eq!(w.still_for(), Some(s(58)));
    }

    #[test]
    fn stillness_counts_distinct_captures_only() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let waiting = Some(AgentState::Waiting);
        let mut w = ScreenWatch::default();
        // One capture, used by every tick until the next lands.
        w.observe(1, waiting, None, rd("menu", t0), t0);
        w.observe(1, waiting, None, rd("menu", t0), t0 + s(1));
        w.observe(1, waiting, None, rd("menu", t0), t0 + s(2));
        assert_eq!(w.still_for(), Some(Duration::ZERO), "one capture");
        // A second capture confirms it.
        w.observe(1, waiting, None, rd("menu", t0 + s(3)), t0 + s(3));
        assert_eq!(w.still_for(), Some(s(3)));
    }

    fn counted(n: usize, at: Instant) -> Option<ScreenRead<'static>> {
        Some(ScreenRead {
            text: "x",
            at,
            counts: vec![n, 0],
        })
    }

    #[test]
    fn a_capture_is_stamped_when_it_was_asked_for() {
        let mut w = ScreenWatch::default();
        let asked = w.capture_started();
        assert!(w.capturing);
        // A key is sent while the capture is out, and it lands after.
        let sent = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        w.capture_landed(3, Some("screen".into()), asked, true);
        let (tab, text, at) = w.captured.clone().unwrap();
        assert_eq!((tab, text.as_deref(), w.capturing), (3, Some("screen"), false));
        // So it is no read made after the key.
        assert_eq!(at, asked);
        assert!(at <= sent);
        // One for an attempt the run left is dropped.
        let asked = w.capture_started();
        w.capture_landed(3, Some("screen".into()), asked, false);
        assert!(w.captured.is_none() && !w.capturing);
    }

    #[test]
    fn a_baseline_takes_the_lines_on_screen_as_stale() {
        let t0 = Instant::now();
        let running = Some(AgentState::Running);
        let mut w = ScreenWatch::default();
        assert_eq!(w.baseline(), None);
        w.observe(1, running, None, counted(2, t0), t0);
        w.resumed();
        assert_eq!(w.baseline(), Some(&[2, 0][..]));
        // Lines scrolling off never lower it.
        w.observe(1, running, None, counted(1, t0), t0);
        w.observe(1, running, None, counted(0, t0), t0);
        assert_eq!(w.baseline(), Some(&[2, 0][..]));
        // A park takes the screen then as the new baseline.
        w.observe(1, running, None, counted(3, t0), t0);
        w.parked();
        assert_eq!(w.baseline(), Some(&[3, 0][..]));
    }

    #[test]
    fn a_shrink_then_a_grow_brings_no_stale_line_back() {
        let t0 = Instant::now();
        let running = Some(AgentState::Running);
        let mut w = ScreenWatch::default();
        w.observe(1, running, None, counted(1, t0), t0);
        w.resumed();
        // The pane shrinks (the line goes), then grows (tmux brings it back).
        w.observe(1, running, None, counted(0, t0), t0);
        w.observe(1, running, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), Some(&[1, 0][..]), "still stale");
    }

    #[test]
    fn a_blank_then_a_full_read_brings_no_stale_line_back() {
        let t0 = Instant::now();
        let running = Some(AgentState::Running);
        let mut w = ScreenWatch::default();
        w.observe(1, running, None, counted(1, t0), t0);
        w.parked();
        // A just-built view's blank grid, then the screen drawn again.
        w.observe(1, running, None, counted(0, t0), t0);
        w.observe(1, running, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), Some(&[1, 0][..]));
    }

    #[test]
    fn a_run_loaded_at_startup_takes_its_first_screen_as_stale() {
        let t0 = Instant::now();
        let running = Some(AgentState::Running);
        let mut w = ScreenWatch::loaded();
        // Unreadable at first: nothing taken yet.
        w.observe(4, running, None, None, t0);
        assert_eq!(w.baseline(), None);
        // Nor while it waits or has not reported: that screen may be the
        // live prompt or login to park on.
        w.observe(4, Some(AgentState::Waiting), None, counted(1, t0), t0);
        w.observe(4, None, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), None);
        w.observe(4, running, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), Some(&[1, 0][..]));
        // Later reads leave it.
        w.observe(4, running, None, counted(2, t0), t0);
        assert_eq!(w.baseline(), Some(&[1, 0][..]));
        // A new attempt's tab is fresh: nothing on it is stale.
        w.observe(5, running, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), None);
        // A run not loaded at startup takes nothing as stale.
        let mut w = ScreenWatch::default();
        w.observe(4, running, None, counted(1, t0), t0);
        assert_eq!(w.baseline(), None);
    }

    #[test]
    fn baselined_matches_are_skipped() {
        let k = AgentKind::ClaudeCode;
        let stale = "  ⎿  Login expired · Please run /login";
        let base = screen_counts(&k, stale);
        assert_eq!(screen_cause_since(&k, stale, now(), Some(&base)), None);
        let again = format!("{stale}\n> retry\n  ⎿  Login expired · Please run /login");
        assert_eq!(
            screen_cause_since(&k, &again, now(), Some(&base)),
            Some(StopCause::Login)
        );
    }

    #[test]
    fn a_screen_park_ends_only_on_new_hook_activity() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(1);
        let mut w = ScreenWatch::default();
        w.observe(1, Some(AgentState::Running), Some(t0), rd("menu", t0), t0);
        w.parked();
        // Codex still says running at its prompt: that is not back.
        assert!(!w.back_from_park(true, Some(t0)));
        assert!(w.back_from_park(true, Some(later)));
        w.resumed();
        // A park that was not the screen's needs nothing more.
        assert!(w.back_from_park(false, Some(t0)));
    }

    #[test]
    fn after_a_restart_the_first_stamp_is_the_parks() {
        let t0 = Instant::now();
        let mut w = ScreenWatch::default();
        // No record loaded yet: not back.
        assert!(!w.back_from_park(true, None));
        // The first stamp seen is the park's, not news.
        assert!(!w.back_from_park(true, Some(t0)));
        assert!(!w.back_from_park(true, Some(t0)));
        assert!(w.back_from_park(true, Some(t0 + Duration::from_secs(5))));
    }

    #[test]
    fn the_notes_are_the_fixed_copy() {
        assert_eq!(
            login_note("Claude Code"),
            "Claude Code isn't signed in on this Mac; sign in in its tab, then Retry"
        );
        assert_eq!(
            permission_note("implement", "Bash command"),
            "implement stopped to ask for permission: Bash command"
        );
        assert_eq!(
            unknown_note("implement"),
            "implement is waiting on something openOrchestra doesn't recognise; check its tab"
        );
    }
}
