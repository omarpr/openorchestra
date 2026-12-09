//! The run state machine: a pure description of where a run is and what
//! the app should do next. It never touches the clock, disk or tmux.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::blueprint::{Blueprint, ForemanJob, Stage, CONFLICT, END};
use crate::result::{value_text, StageResult};
use crate::skills::SkillReview;
use crate::review::{answers_feedback, item_request, parse_items, PlanItem, ReviewAnswer};

/// A run that would need more stage attempts than this is stopped.
pub const MAX_ATTEMPTS: usize = 20;

/// The attempts one re-verify lap takes: verify, sync_base, create_pr,
/// monitor_ci and the handoff again ([`Run::reverify`]).
pub const REVERIFY_LAP: usize = 5;

/// A usage limit this soon after continuing from one counts as "again".
pub const LIMIT_AGAIN_MINUTES: i64 = 10;

/// A usage limit that resets further off than this moves its stage to
/// another agent ([`Run::limit_switch`]); a nearer one is waited out.
pub const LIMIT_SWITCH_MINUTES: i64 = 30;

/// A plan may split an idea into at most this many items.
pub const MAX_ITEMS: usize = 12;

/// The reason a run the user stopped carries in its `Failed` state.
pub const STOPPED_REASON: &str = "stopped by you";

/// The reason the unfinished attempt of a run marked done by hand
/// ([`Run::mark_done`]) carries in its `Fail` result. Recorded as a `Fail`,
/// a result shape every build reads (dev and release builds share the run
/// files); with the run's `marked_done_at` it reads as ended by you, not
/// as a failure ([`Run::ended_by_you`]).
pub const ENDED_REASON: &str = "ended by you";

/// The reasons a run is held ([`Run::hold`]): its PR stays a draft and the
/// run waits for the owner, completed.
pub const HOLD_RISK_HIGH: &str = "Merge risk high";
pub const HOLD_NO_PROOF: &str = "No proof of the UI change";
pub const HOLD_COULD_NOT_RUN: &str = "The app could not run for verification";
pub const HOLD_NOT_ATTACHED: &str = "Proof could not be attached";
pub const HOLD_CHANGED: &str = "Changed after verification";
/// The branch changes the repository's CI workflows (`.github/workflows/`),
/// which decide what CI checks: only the owner takes such a PR out of draft.
pub const HOLD_WORKFLOWS: &str = "Changes CI workflows";

/// Where a run is. `Split`: an idea split into `items` item runs, waiting
/// on them. `Queued`: waiting since `since` for a free slot to start.
/// `Held`: an item waiting on item `on` of its idea.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunState {
    Running {
        stage: String,
    },
    AwaitingApproval {
        stage: String,
    },
    NeedsYou {
        stage: String,
        question: String,
    },
    Failed {
        stage: String,
        reason: String,
    },
    Completed,
    Split {
        items: u32,
    },
    Queued {
        since: String,
    },
    Held {
        on: u32,
    },
    /// The stage's agent hit its usage limit; the run waits, without a
    /// slot, until `until` (an RFC 3339 stamp), then continues.
    Limited {
        stage: String,
        agent: String,
        until: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageAttempt {
    pub stage: String,
    pub attempt: u32,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub inputs: BTreeMap<String, String>,
    pub result: Option<StageResult>,
    pub corrections: u32,
    pub nudges: u32,
    /// Set by the app to the agent tab running the attempt; never read here.
    #[serde(default)]
    pub tab_id: Option<u64>,
    /// Questions this attempt asked that were answered in place.
    #[serde(default)]
    pub exchanges: Vec<Exchange>,
    /// The reviewer's answers to the open questions of this attempt's
    /// result.
    #[serde(default)]
    pub review_answers: Vec<ReviewAnswer>,
    /// For an attempt of the verify stage: the id of the branch's change
    /// the app read when the attempt finished. Set by the app; `None` when
    /// it was not read (which counts as changed since).
    #[serde(default)]
    pub verified_change: Option<String>,
    /// The agent this attempt runs on in place of its stage's own, and the
    /// one it left: the attempt before it hit that agent's usage limit
    /// ([`Run::switch_agent`]). `None` on the stage's own agent.
    #[serde(default)]
    pub switch: Option<AgentSwitch>,
}

/// A stage attempt moved off an agent at its usage limit: `from` hit the
/// limit, `to` runs the attempt (agent kinds: `claude-code`, `codex`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSwitch {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub task_id: String,
    pub request: String,
    pub blueprint: String,
    pub created_at: String,
    pub state: RunState,
    pub attempts: Vec<StageAttempt>,
    pub pending_note: Option<String>,
    /// Per-run approval marks by stage name; they win over the blueprint's.
    #[serde(default)]
    pub approvals: BTreeMap<String, bool>,
    /// The run's blueprint snapshot was written when the run was reloaded,
    /// not when it started (an M1 run, which had none).
    #[serde(default)]
    pub snapshot_late: bool,
    /// The user paused the running stage's agent; cleared by any result
    /// (an unreadable one too), a stall, retry, stop or new attempt.
    #[serde(default)]
    pub paused: bool,
    /// Rounds a Retry granted a stage beyond its `max_rounds`, by stage.
    #[serde(default)]
    pub extra_rounds: BTreeMap<String, u32>,
    /// How many attempts the run had at its last Retry; the run-wide cap
    /// counts from there.
    #[serde(default)]
    pub attempts_at_retry: usize,
    /// For an item run, the id of the idea run it was split from.
    #[serde(default)]
    pub parent: Option<String>,
    /// For an item run, its 1-based place in the idea's plan.
    #[serde(default)]
    pub item: Option<u32>,
    /// The idea's Done outputs by stage, as lines, captured at the split; a
    /// stage-named input this run has no attempt for reads them.
    #[serde(default)]
    pub inherited: BTreeMap<String, String>,
    /// For an item run, the idea's request (its `idea` input).
    #[serde(default)]
    pub idea_request: Option<String>,
    /// For an item run, the branch its changes sit on (its `base` input):
    /// the item below's branch, or the default branch for item 1. Set by
    /// the app, which knows the branches.
    #[serde(default)]
    pub base: Option<String>,
    /// For an item run, the commit its branch was cut from, or last
    /// rebased onto: everything past it in the branch is the item's own
    /// (R29). Set by the app; `None` for a run from before it was kept.
    #[serde(default)]
    pub cut_from: Option<String>,
    /// Usage limits in a row, with no result between them; a result resets it.
    #[serde(default)]
    pub limit_streak: u32,
    /// When the run last continued after a usage limit (RFC 3339).
    #[serde(default)]
    pub limit_continued_at: Option<String>,
    /// Why the app parked the run from its agent's screen
    /// ([`Run::stalled_on`]); cleared once it moves on.
    #[serde(default)]
    pub parked_on: Option<ParkedOn>,
    /// Why a completed run's PR was left a draft for the owner
    /// ([`Run::hold`]): one of the `HOLD_` reasons. Cleared by
    /// [`Run::release_hold`] and [`Run::retry_held`].
    #[serde(default)]
    pub held: Option<String>,
    /// The verification skill the run waits on the owner to approve before
    /// its verify stage starts ([`Run::hold_for_skill`]); cleared once it
    /// moves on.
    #[serde(default)]
    pub skill_review: Option<SkillReview>,
    /// What the run already told its Linear ticket, by event key (the app
    /// posts each once).
    #[serde(default)]
    pub linear_posted: Vec<String>,
    /// When the owner marked the run done by hand (RFC 3339,
    /// [`Run::mark_done`]); `None` for a run that finished on its own.
    #[serde(default)]
    pub marked_done_at: Option<String>,
    /// What the run's worktree's own git config was when its first stage
    /// launched (its idea's, for an item; taken again when the owner
    /// retries a run stopped because it changed), as the app fingerprints
    /// it. The app's git refuses to
    /// run once it differs. Set by the app; `None` until a stage launches,
    /// and for a run from before it was kept.
    #[serde(default)]
    pub git_config: Option<String>,
    /// Set by the app, never from a stage's result: how many attempts the
    /// run had when the app's own check stopped it because its worktree's
    /// git config changed ([`Run::git_config_refused`]). Only the owner's
    /// Retry of a run stopped that way takes the new config
    /// ([`Run::stopped_for_git_config`]). `None` for a run from before it
    /// was kept: its Retry keeps the record.
    #[serde(default)]
    pub git_config_refused_at: Option<usize>,
}

/// What a run parked from its agent's screen waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkedOn {
    /// `login`, `permission`, `trust` or `unknown`.
    pub cause: String,
    /// The agent's kind (`claude-code`, `codex`, …).
    pub agent: String,
}

/// Seconds since the Unix epoch of an RFC 3339 stamp (`2026-11-26T10:00:00Z`,
/// with optional fraction and `+hh:mm` offset), or `None` if it isn't one.
fn rfc3339_secs(stamp: &str) -> Option<i64> {
    let b = stamp.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let digits = b.get(from..from + len)?;
        digits.iter().all(u8::is_ascii_digit).then(|| {
            digits
                .iter()
                .fold(0i64, |n, d| n * 10 + i64::from(d - b'0'))
        })
    };
    let sep = |at: usize, want: &[u8]| b.get(at).is_some_and(|c| want.contains(c));
    if !(sep(4, b"-") && sep(7, b"-") && sep(10, b"Tt ") && sep(13, b":") && sep(16, b":")) {
        return None;
    }
    let (y, m, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hh, mm, ss) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let mut at = 19;
    if sep(at, b".") {
        at += 1;
        let start = at;
        while b.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == start {
            return None;
        }
    }
    let offset = match b.get(at)? {
        b'Z' | b'z' if at + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == b.len() && sep(at + 3, b":") => {
            let secs = num(at + 1, 2)? * 3600 + num(at + 4, 2)? * 60;
            if *sign == b'-' {
                -secs
            } else {
                secs
            }
        }
        _ => return None,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

/// The RFC 3339 stamp, in UTC, of `secs` seconds since the Unix epoch
/// (`1970-01-01T00:03:20Z` for 200): [`rfc3339_secs`] the other way.
fn rfc3339_of_secs(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // The civil date of a day count (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The items of a split stage's `outputs`, or why the plan cannot be
/// split: none, more than [`MAX_ITEMS`], or unreadable ones.
fn split_items(outputs: &BTreeMap<String, serde_json::Value>) -> Result<Vec<PlanItem>, String> {
    match outputs.get("items").and_then(parse_items) {
        None => Err("the plan's items could not be read".to_string()),
        Some(items) if items.is_empty() => Err("the plan has no items".to_string()),
        Some(items) if items.len() > MAX_ITEMS => Err(format!(
            "the plan has more than {MAX_ITEMS} items; make it shorter"
        )),
        Some(items) => Ok(items),
    }
}

/// Why a running stage stopped with no result, which names what to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallCause {
    /// The agent went idle again after a nudge.
    NoResult,
    /// The agent never reported any state after its tab opened.
    NotStarted,
    /// The agent's process is gone.
    Exited,
    /// openOrchestra could not tell whether the agent is still running.
    Unreachable,
    /// The stage's tab was closed.
    TabClosed,
    /// openOrchestra quit before the stage got its tab, or in the middle of
    /// a stage it runs itself.
    Interrupted,
}

impl StallCause {
    /// The question the parked run shows for `stage`.
    pub fn question(self, stage: &str) -> String {
        match self {
            StallCause::NoResult => format!("The {stage} agent stopped without writing its result."),
            StallCause::NotStarted => format!(
                "The {stage} agent has not started. Check its tab; it may be waiting on a folder-trust prompt."
            ),
            StallCause::Exited => format!("The {stage} agent exited."),
            StallCause::Unreachable => {
                format!("openOrchestra could not tell whether the {stage} agent is still running.")
            }
            StallCause::TabClosed => {
                format!("The {stage} tab was closed before its agent wrote a result.")
            }
            StallCause::Interrupted => {
                format!("The {stage} stage was cut short when openOrchestra quit.")
            }
        }
    }
}

/// One question an agent asked and the answer it was given, kept on the
/// attempt that asked it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exchange {
    pub question: String,
    pub answer: String,
    pub asked_at: String,
    pub answered_at: String,
}

/// What the app should do after a state change.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Open an agent for this stage attempt.
    Start { stage: String, attempt: u32 },
    /// The app runs this (foreman) stage itself.
    Foreman { stage: String },
    /// Send this message to the stage's agent so it rewrites its result.
    Correct { message: String },
    /// Type this answer into the running agent.
    Answer { text: String },
    /// A split stage was approved: the app calls [`Run::split`].
    Split,
    /// Nothing to do until the user acts.
    Park,
    /// The run failed.
    Fail,
    /// The run completed.
    Finish,
}

/// A Done attempt's outputs as a later stage's input: one `name: value`
/// line per output ([`value_text`]), a list or object pretty-printed over
/// the lines after it.
pub fn outputs_lines(outputs: &BTreeMap<String, serde_json::Value>) -> String {
    outputs
        .iter()
        .map(|(k, v)| format!("{k}: {}", value_text(v)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A Done attempt's outputs as later stages read them. Once its open
/// questions were answered at approval, they go on as `answered_questions`
/// (each question with the answer chosen) in place of `open_questions`, so
/// a later stage does not take them for still open and ask them again.
fn done_lines(attempt: &StageAttempt) -> Option<String> {
    let Some(StageResult::Done { outputs, .. }) = &attempt.result else {
        return None;
    };
    if attempt.review_answers.is_empty() {
        return Some(outputs_lines(outputs));
    }
    let mut outputs = outputs.clone();
    outputs.remove("open_questions");
    let answered = attempt
        .review_answers
        .iter()
        .map(|a| serde_json::json!({"question": a.question, "answer": a.answer}))
        .collect();
    outputs.insert(
        "answered_questions".to_string(),
        serde_json::Value::Array(answered),
    );
    Some(outputs_lines(&outputs))
}

impl Run {
    pub fn start(
        id: &str,
        task_id: &str,
        request: &str,
        bp: &Blueprint,
        approvals: BTreeMap<String, bool>,
        now: &str,
    ) -> (Run, Step) {
        let mut run = Run {
            id: id.to_string(),
            task_id: task_id.to_string(),
            request: request.to_string(),
            blueprint: bp.name.clone(),
            created_at: now.to_string(),
            state: RunState::Completed,
            attempts: Vec::new(),
            pending_note: None,
            approvals,
            snapshot_late: false,
            paused: false,
            extra_rounds: BTreeMap::new(),
            attempts_at_retry: 0,
            parent: None,
            item: None,
            inherited: BTreeMap::new(),
            idea_request: None,
            base: None,
            cut_from: None,
            limit_streak: 0,
            limit_continued_at: None,
            parked_on: None,
            held: None,
            skill_review: None,
            linear_posted: Vec::new(),
            marked_done_at: None,
            git_config: None,
            git_config_refused_at: None,
        };
        let step = run.begin(bp, &bp.start.clone(), now);
        (run, step)
    }

    /// Whether `stage` pauses for approval: always for a split stage of an
    /// idea (a run that is not an item), else this run's mark, else the
    /// blueprint's.
    pub fn needs_approval(&self, stage: &Stage) -> bool {
        (stage.split.is_some() && self.parent.is_none())
            || self
                .approvals
                .get(&stage.name)
                .copied()
                .unwrap_or(stage.approval)
    }

    /// Each attempt's stage paired with the next attempt's stage, in order;
    /// a rerun is a pair with the same stage.
    pub fn path(&self) -> Vec<(String, String)> {
        self.attempts
            .windows(2)
            .map(|w| (w[0].stage.clone(), w[1].stage.clone()))
            .collect()
    }

    pub fn current(&self) -> Option<&StageAttempt> {
        self.attempts.last()
    }

    pub fn current_mut(&mut self) -> Option<&mut StageAttempt> {
        self.attempts.last_mut()
    }

    /// Whether the run is still under way: running, waiting on the user,
    /// split into items still being built, queued or held. A task with an
    /// active run starts no other.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            RunState::Running { .. }
                | RunState::AwaitingApproval { .. }
                | RunState::NeedsYou { .. }
                | RunState::Split { .. }
                | RunState::Queued { .. }
                | RunState::Held { .. }
                | RunState::Limited { .. }
        )
    }

    /// Whether the run takes one of the slots the cap on active runs
    /// allows, following workflow `bp`: only while a stage is running, and
    /// not while it waits on CI (a `watch_ci` job, which can wait for two
    /// hours). The stage a red CI routes to takes a slot again.
    pub fn counts_toward_cap(&self, bp: &Blueprint) -> bool {
        match &self.state {
            RunState::Running { stage } => !matches!(
                bp.stage(stage).and_then(|s| s.does),
                Some(crate::blueprint::ForemanJob::WatchCi)
            ),
            _ => false,
        }
    }

    /// Whether the user stopped the run.
    pub fn is_stopped(&self) -> bool {
        matches!(&self.state, RunState::Failed { reason, .. } if reason == STOPPED_REASON)
    }

    /// Stop the run: its current attempt fails with [`STOPPED_REASON`] (an
    /// existing result is kept) and the run is `Failed`, so a retry starts
    /// a new attempt. A `Queued` run fails at the stage it would start at
    /// and leaves the queue. `Park`, changing nothing, unless running,
    /// waiting on the user or queued.
    pub fn stop(&mut self, bp: &Blueprint, now: &str) -> Step {
        let stage = match &self.state {
            RunState::Running { stage }
            | RunState::AwaitingApproval { stage }
            | RunState::NeedsYou { stage, .. }
            | RunState::Limited { stage, .. } => stage.clone(),
            RunState::Queued { .. } => self.waiting_stage(bp),
            _ => return Step::Park,
        };
        if let Some(cur) = self.current_mut() {
            if cur.result.is_none() {
                cur.result = Some(StageResult::Fail {
                    reason: STOPPED_REASON.to_string(),
                });
            }
            if cur.finished_at.is_none() {
                cur.finished_at = Some(now.to_string());
            }
        }
        self.paused = false;
        self.limit_streak = 0;
        self.limit_continued_at = None;
        self.parked_on = None;
        self.skill_review = None;
        self.fail(&stage, STOPPED_REASON.to_string())
    }

    /// Mark the run done by hand, for a run that is stuck: its current
    /// attempt, if unfinished, ends at `now` with a `Fail` result of
    /// [`ENDED_REASON`] (an existing result is kept), the pause, limit, park and skill review
    /// clear as on [`Run::stop`], and the run is `Completed`, stamped in
    /// `marked_done_at` (`now`, epoch seconds as the app's stamps are, kept
    /// as RFC 3339). Not a failure: it is no longer active, and an item
    /// counts as completed for its chain. `Finish`; `Park`, changing
    /// nothing, when the run is completed already or a split idea (its
    /// items carry the work).
    pub fn mark_done(&mut self, _bp: &Blueprint, now: &str) -> Step {
        if matches!(self.state, RunState::Completed | RunState::Split { .. }) {
            return Step::Park;
        }
        if let Some(cur) = self.current_mut() {
            if cur.result.is_none() {
                cur.result = Some(StageResult::Fail {
                    reason: ENDED_REASON.to_string(),
                });
            }
            if cur.finished_at.is_none() {
                cur.finished_at = Some(now.to_string());
            }
        }
        self.paused = false;
        self.limit_streak = 0;
        self.limit_continued_at = None;
        self.parked_on = None;
        self.skill_review = None;
        self.marked_done_at = Some(match now.trim().parse::<i64>() {
            Ok(secs) => rfc3339_of_secs(secs),
            Err(_) => now.to_string(),
        });
        self.state = RunState::Completed;
        Step::Finish
    }

    /// Whether attempt `index` was ended by the owner marking the run done
    /// ([`Run::mark_done`]): its `Fail` result is [`ENDED_REASON`] in a run
    /// marked done. Not a failure.
    pub fn ended_by_you(&self, index: usize) -> bool {
        self.marked_done_at.is_some()
            && self.attempts.get(index).is_some_and(|a| {
                matches!(&a.result, Some(StageResult::Fail { reason }) if reason == ENDED_REASON)
            })
    }

    /// Mark the running stage's agent paused. `false`, changing nothing,
    /// unless running and not already paused.
    pub fn pause(&mut self) -> bool {
        if self.paused || self.running_stage().is_none() {
            return false;
        }
        self.paused = true;
        true
    }

    /// Clear the pause. `false`, changing nothing, unless paused and running.
    pub fn resume(&mut self) -> bool {
        if !self.paused || self.running_stage().is_none() {
            return false;
        }
        self.paused = false;
        true
    }

    /// Count a nudge on the current attempt. `false`, changing nothing,
    /// unless running (and not paused) or stalled.
    pub fn nudge(&mut self) -> bool {
        let live = (self.running_stage().is_some() && !self.paused) || self.is_stalled();
        if !live {
            return false;
        }
        let Some(cur) = self.current_mut() else {
            return false;
        };
        cur.nudges += 1;
        true
    }

    fn fail(&mut self, stage: &str, reason: String) -> Step {
        self.state = RunState::Failed {
            stage: stage.to_string(),
            reason,
        };
        self.git_config_refused_at = None;
        Step::Fail
    }

    /// The app's own check of the worktree's git config stopped this failed
    /// run (the app calls it right after [`Run::foreman_failed`]). Nothing
    /// a stage's result says sets it.
    pub fn git_config_refused(&mut self) {
        if matches!(self.state, RunState::Failed { .. }) {
            self.git_config_refused_at = Some(self.attempts.len());
        }
    }

    /// Whether the run is stopped because the app's own check found its
    /// worktree's git config changed ([`Run::git_config_refused`]), at its
    /// latest attempt.
    pub fn stopped_for_git_config(&self) -> bool {
        matches!(self.state, RunState::Failed { .. }) && self.git_config_refused_at == Some(self.attempts.len())
    }

    fn latest_done_lines(&self, stage: &str) -> Option<String> {
        self.attempts
            .iter()
            .rev()
            .filter(|a| a.stage == stage)
            .find_map(done_lines)
    }

    /// Whether the run has used its [`MAX_ATTEMPTS`] since its last Retry:
    /// a new attempt would fail it.
    fn out_of_attempts(&self) -> bool {
        self.attempts.len().saturating_sub(self.attempts_at_retry) >= MAX_ATTEMPTS
    }

    fn attempts_of(&self, stage: &str) -> u32 {
        self.attempts.iter().filter(|a| a.stage == stage).count() as u32
    }

    /// How many attempts `stage` may have: its `max_rounds` plus the rounds
    /// a Retry granted it; `None` when it has no cap.
    fn round_limit(&self, stage: &Stage) -> Option<u32> {
        // Saturating: a workflow may cap a stage at u32::MAX rounds.
        let extra = self.extra_rounds.get(&stage.name).copied().unwrap_or(0);
        stage.max_rounds.map(|cap| cap.saturating_add(extra))
    }

    /// The `outcome` output of the latest Done attempt of `stage`.
    pub fn last_outcome(&self, stage: &str) -> Option<String> {
        self.attempts
            .iter()
            .rev()
            .filter(|a| a.stage == stage)
            .find_map(|a| match &a.result {
                Some(StageResult::Done { outputs, .. }) => outputs
                    .get("outcome")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                _ => None,
            })
    }

    fn begin(&mut self, bp: &Blueprint, stage_name: &str, now: &str) -> Step {
        let Some(stage) = bp.stage(stage_name) else {
            return self.fail(stage_name, format!("unknown stage {stage_name:?}"));
        };
        if self.out_of_attempts() {
            return self.fail(
                stage_name,
                format!("stopped after {MAX_ATTEMPTS} stage attempts"),
            );
        }
        let mut question_inputs = BTreeMap::new();
        if bp.question_stage.as_deref() == Some(stage_name) {
            let Some((asking, question)) = self.asked_before_answer_stage(stage_name) else {
                return self.fail(stage_name, "there is no Factory question to answer".into());
            };
            question_inputs.insert("question", question.to_string());
            question_inputs.insert("asking_stage", asking.stage.clone());
            let context = asking.inputs.iter().filter(|(key, _)| key.as_str() != "request")
                .map(|(key, value)| format!("{key}: {value}")).collect::<Vec<_>>().join("\n");
            question_inputs.insert("context", context);
        }
        if let Some(limit) = self.round_limit(stage) {
            if self.attempts_of(stage_name) >= limit {
                return self.fail(
                    stage_name,
                    format!("{stage_name} reached its limit of {limit} rounds"),
                );
            }
        }
        let attempt = 1 + self.attempts_of(stage_name);
        let none = || "(none)".to_string();
        // A note is for an agent: a foreman stage leaves it for the next.
        let foreman = bp.is_foreman(stage);
        let mut inputs = BTreeMap::new();
        for field in &stage.inputs {
            let name = field.name.as_str();
            let value = if name == "request" {
                self.request.clone()
            } else if let Some(value) = question_inputs.remove(name) {
                value
            } else if bp.stages.contains_key(name) {
                self.latest_done_lines(name)
                    .or_else(|| self.inherited.get(name).cloned())
                    .unwrap_or_else(none)
            } else if name == "feedback" {
                let note = if foreman {
                    self.pending_note.clone()
                } else {
                    self.pending_note.take()
                };
                note.unwrap_or_else(none)
            } else {
                // Any other name: the outputs of the latest attempt of a
                // different stage that is Done, so a retry of this stage
                // still sees what the earlier stage produced.
                self.attempts
                    .iter()
                    .rev()
                    .filter(|a| a.stage != stage_name)
                    .find_map(done_lines)
                    .unwrap_or_else(none)
            };
            inputs.insert(name.to_string(), value);
        }
        if self.item.is_some() {
            inputs.insert("item".to_string(), self.request.clone());
            let idea = self.idea_request.clone().unwrap_or_else(none);
            inputs.insert("idea".to_string(), idea);
        }
        if let Some(base) = &self.base {
            inputs.insert("base".to_string(), base.clone());
        }
        if let Some(note) = self.pending_note.take_if(|_| !foreman) {
            inputs.insert("note".to_string(), note);
        }
        self.paused = false;
        self.attempts.push(StageAttempt {
            stage: stage_name.to_string(),
            attempt,
            started_at: now.to_string(),
            finished_at: None,
            inputs,
            result: None,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: Vec::new(),
            review_answers: Vec::new(),
            verified_change: None,
            switch: None,
        });
        self.state = RunState::Running {
            stage: stage_name.to_string(),
        };
        if bp.is_foreman(stage) {
            Step::Foreman {
                stage: stage_name.to_string(),
            }
        } else {
            Step::Start {
                stage: stage_name.to_string(),
                attempt,
            }
        }
    }

    fn route(&mut self, bp: &Blueprint, next: &str, now: &str) -> Step {
        self.paused = false;
        if next == END {
            self.state = RunState::Completed;
            Step::Finish
        } else {
            self.begin(bp, next, now)
        }
    }

    /// Check a `Done` result against the stage; returns the resolved `next`.
    fn validate(
        stage: &Stage,
        next: &Option<String>,
        outputs: &BTreeMap<String, serde_json::Value>,
    ) -> Result<String, String> {
        let allowed: Vec<&str> = stage.to.iter().map(|r| r.stage.as_str()).collect();
        let resolved = match next {
            Some(n) => n.clone(),
            None if allowed.len() == 1 => allowed[0].to_string(),
            None => {
                return Err(format!(
                    "\"next\" is missing; set it to one of: {}",
                    allowed.join(", ")
                ))
            }
        };
        if !allowed.contains(&resolved.as_str()) {
            return Err(format!(
                "\"next\" is {resolved:?}; set it to one of: {}",
                allowed.join(", ")
            ));
        }
        let missing: Vec<&str> = stage
            .outputs
            .iter()
            .map(|f| f.name.as_str())
            .filter(|n| !outputs.contains_key(*n))
            .collect();
        if !missing.is_empty() {
            return Err(format!("missing outputs: {}", missing.join(", ")));
        }
        Ok(resolved)
    }

    /// One correction is allowed per attempt; the second invalid result fails.
    fn invalid(&mut self, problem: String) -> Step {
        let stage = self.current().map(|a| a.stage.clone()).unwrap_or_default();
        let Some(cur) = self.current_mut() else {
            return Step::Park;
        };
        if cur.corrections == 0 {
            cur.corrections += 1;
            Step::Correct {
                message: format!(
                    "Your result was not accepted: {problem}. Write the result file again, corrected."
                ),
            }
        } else {
            self.fail(
                &stage,
                format!("the agent's result was still invalid after a correction: {problem}"),
            )
        }
    }

    fn running_stage(&self) -> Option<String> {
        match &self.state {
            RunState::Running { stage } => Some(stage.clone()),
            _ => None,
        }
    }

    fn finish_current(&mut self, result: StageResult, now: &str) {
        if let Some(cur) = self.current_mut() {
            cur.result = Some(result);
            cur.finished_at = Some(now.to_string());
        }
    }

    fn asked_before_answer_stage(&self, answer_stage: &str) -> Option<(&StageAttempt, &str)> {
        let asking = self.attempts.iter().rev().find(|attempt| attempt.stage != answer_stage)?;
        match asking.result.as_ref()? {
            StageResult::Ask { question } => Some((asking, question)),
            _ => None,
        }
    }

    fn ask(&mut self, bp: &Blueprint, stage: String, question: String, now: &str) -> Step {
        self.finish_current(StageResult::Ask { question: question.clone() }, now);
        if let Some(answer_stage) = bp.question_stage.as_deref() {
            if answer_stage == stage {
                return self.fail(&stage, format!("the second agent could not answer without more information: {question}"));
            }
            return self.begin(bp, answer_stage, now);
        }
        self.state = RunState::NeedsYou { stage, question };
        Step::Park
    }

    pub fn apply_result(&mut self, bp: &Blueprint, result: StageResult, now: &str) -> Step {
        let Some(stage_name) = self.running_stage() else {
            return Step::Park;
        };
        self.paused = false;
        self.limit_streak = 0;
        self.parked_on = None;
        self.skill_review = None;
        let Some(stage) = bp.stage(&stage_name) else {
            return self.fail(&stage_name, format!("unknown stage {stage_name:?}"));
        };
        match result {
            StageResult::Done { next, outputs } => {
                let resolved = match Self::validate(stage, &next, &outputs) {
                    Ok(n) => n,
                    Err(problem) => return self.invalid(problem),
                };
                if bp.question_stage.as_deref() == Some(&stage_name) {
                    let Some(answer) = outputs.get("answer").and_then(|a| a.as_str()).filter(|a| !a.trim().is_empty()) else {
                        return self.invalid("answer must be nonempty text".into());
                    };
                    let Some((asking, question)) = self.asked_before_answer_stage(&stage_name) else {
                        return self.fail(&stage_name, "there is no Factory question to answer".into());
                    };
                    let resume_stage = asking.stage.clone();
                    let previous_note = asking.inputs.get("note").or_else(|| asking.inputs.get("feedback"))
                        .filter(|note| note.as_str() != "(none)");
                    let answer_note = exchange_note(question, answer);
                    let note = previous_note.map_or_else(|| answer_note.clone(), |previous| format!("{previous}\n\n{answer_note}"));
                    self.finish_current(StageResult::Done { next: Some(resume_stage.clone()), outputs }, now);
                    self.pending_note = Some(note);
                    return self.begin(bp, &resume_stage, now);
                }
                if bp.question_stage.is_some() {
                    if let Some(questions) = outputs.get("open_questions") {
                        match crate::parse_open_questions(questions) {
                            None => return self.invalid("open_questions must be a JSON list of questions".into()),
                            Some(list) if !list.is_empty() => return self.ask(bp, stage_name, crate::result::value_text(questions), now),
                            Some(_) => {}
                        }
                    }
                }
                // A plan that cannot be split is sent back to the planner
                // now, not after the owner approved it ([`Run::split`]
                // checks again).
                if stage.split.is_some() && self.parent.is_none() {
                    if let Err(problem) = split_items(&outputs) {
                        return self.invalid(problem);
                    }
                }
                self.finish_current(
                    StageResult::Done {
                        next: Some(resolved.clone()),
                        outputs,
                    },
                    now,
                );
                if bp.question_stage.is_none() && self.needs_approval(stage) {
                    self.state = RunState::AwaitingApproval { stage: stage_name };
                    Step::Park
                } else {
                    self.route(bp, &resolved, now)
                }
            }
            StageResult::Ask { question } => self.ask(bp, stage_name, question, now),
            StageResult::Fail { reason } => {
                self.finish_current(
                    StageResult::Fail {
                        reason: reason.clone(),
                    },
                    now,
                );
                self.fail(&stage_name, reason)
            }
        }
    }

    /// The result file was not valid JSON or not one of the three shapes.
    pub fn apply_unreadable(&mut self, error: &str, _now: &str) -> Step {
        if self.running_stage().is_none() {
            return Step::Park;
        }
        self.paused = false;
        self.limit_streak = 0;
        self.parked_on = None;
        self.skill_review = None;
        self.invalid(format!("the result file could not be read ({error})"))
    }

    /// The running stage's agent hit its usage limit: the run waits in
    /// `Limited` until `until` (RFC 3339) and counts the limit in
    /// `limit_streak`. `Park`, changing nothing, unless running.
    pub fn limited(&mut self, agent: &str, until: &str, _now: &str) -> Step {
        let Some(stage) = self.running_stage() else {
            return Step::Park;
        };
        self.paused = false;
        self.limit_streak += 1;
        self.state = RunState::Limited {
            stage,
            agent: agent.to_string(),
            until: until.to_string(),
        };
        Step::Park
    }

    /// The wait for a usage limit is over: the run is `Running` its stage
    /// again, and `now` is kept for [`Run::limit_again`]. `Park`, changing
    /// nothing, unless `Limited`.
    pub fn continue_after_limit(&mut self, now: &str) -> Step {
        let RunState::Limited { stage, .. } = &self.state else {
            return Step::Park;
        };
        self.state = RunState::Running {
            stage: stage.clone(),
        };
        self.limit_continued_at = Some(now.to_string());
        Step::Park
    }

    /// Whether a limit seen at `now` follows the last continue after one
    /// closely: that continue was less than [`LIMIT_AGAIN_MINUTES`] ago.
    pub fn limit_again(&self, now: &str) -> bool {
        let (Some(then), Some(now)) = (
            self.limit_continued_at.as_deref().and_then(rfc3339_secs),
            rfc3339_secs(now),
        ) else {
            return false;
        };
        (0..LIMIT_AGAIN_MINUTES * 60).contains(&(now - then))
    }

    /// The agents the running stage moved off at their usage limit since it
    /// last began on its own agent: those its newest attempts, each one
    /// switched ([`StageAttempt::switch`]), left. A result, the owner's Retry
    /// or the next stage begins an attempt on the stage's own agent, which
    /// starts this over.
    pub fn limit_left(&self) -> Vec<&str> {
        self.attempts
            .iter()
            .rev()
            .map_while(|a| a.switch.as_ref())
            .map(|s| s.from.as_str())
            .collect()
    }

    /// The agent the running stage moves to now that its `agent` hit a
    /// usage limit at `now` that resets at `until` (RFC 3339 stamps; `None`
    /// when the agent showed no reset): the first of `others`, the agents
    /// that could run it in the app's order, that is not `agent` and that
    /// the stage did not already leave ([`Run::limit_left`]). `None`, to
    /// wait the limit out, when it resets [`LIMIT_SWITCH_MINUTES`] or less
    /// after `now`, no such agent is left, the run is not running, or it
    /// has used its [`MAX_ATTEMPTS`] (a fresh attempt would fail it). A
    /// reset that cannot be read counts as none shown.
    pub fn limit_switch(
        &self,
        agent: &str,
        until: Option<&str>,
        now: &str,
        others: &[&str],
    ) -> Option<String> {
        self.running_stage()?;
        if self.out_of_attempts() {
            return None;
        }
        if let (Some(until), Some(now)) = (until.and_then(rfc3339_secs), rfc3339_secs(now)) {
            if until - now <= LIMIT_SWITCH_MINUTES * 60 {
                return None;
            }
        }
        let left = self.limit_left();
        others
            .iter()
            .find(|o| **o != agent && !left.contains(o))
            .map(|o| o.to_string())
    }

    /// Move the running stage off `from`, at its usage limit, to `to`: its
    /// attempt is left without a result and the stage starts over in a
    /// fresh attempt on `to` ([`StageAttempt::switch`]). Its note is the
    /// one the attempt left began with, then the answers that attempt was
    /// given in place. The attempt left does not count against the stage's
    /// round cap (it is granted one more round), and the limit streak starts
    /// over. `Park`, changing nothing, unless running with an attempt left
    /// under [`MAX_ATTEMPTS`].
    pub fn switch_agent(&mut self, bp: &Blueprint, from: &str, to: &str, now: &str) -> Step {
        let Some(stage) = self.running_stage() else {
            return Step::Park;
        };
        if self.out_of_attempts() {
            return Step::Park;
        }
        // The note the attempt left began with, then the answers it was
        // given in place: the fresh attempt's note.
        self.pending_note = self
            .current()
            .filter(|a| a.stage == stage)
            .and_then(|a| carried_note(bp, a));
        // The attempt left did no round's work: a capped stage is granted
        // one more, so the switch costs it none.
        if bp.stage(&stage).is_some_and(|s| s.max_rounds.is_some()) {
            let extra = self.extra_rounds.entry(stage.clone()).or_insert(0);
            *extra = extra.saturating_add(1);
        }
        self.limit_streak = 0;
        self.limit_continued_at = None;
        self.parked_on = None;
        let step = self.begin(bp, &stage, now);
        if let (Step::Start { .. }, Some(cur)) = (&step, self.current_mut()) {
            cur.switch = Some(AgentSwitch {
                from: from.to_string(),
                to: to.to_string(),
            });
        }
        step
    }

    /// The running stage stopped with no result, for `cause`.
    pub fn stalled(&mut self, cause: StallCause, _now: &str) -> Step {
        let Some(stage) = self.running_stage() else {
            return Step::Park;
        };
        self.park_stalled(cause.question(&stage), None)
    }

    pub fn workflow_stalled(&mut self, bp: &Blueprint, cause: StallCause, now: &str) -> Step {
        if bp.question_stage.is_some() {
            if let Some(stage) = self.running_stage() {
                return self.fail(&stage, cause.question(&stage));
            }
        }
        self.stalled(cause, now)
    }

    /// The running stage stopped with no result, and `question` says why:
    /// the app read `parked_on` from the agent's screen, and keeps it on
    /// the run until it moves on. Parked like [`Run::stalled`], so
    /// [`Run::resume_stalled`] still applies. `Park`, changing nothing,
    /// unless running.
    pub fn stalled_on(&mut self, question: &str, parked_on: ParkedOn, _now: &str) -> Step {
        if self.running_stage().is_none() {
            return Step::Park;
        }
        self.park_stalled(question.to_string(), Some(parked_on))
    }

    /// The verify stage just started is held before its agent starts: its
    /// verification skill (`review`) is not one the owner approved as it is
    /// now. The run waits on the owner like a stall, carrying `review`;
    /// approving it and retrying starts the stage again. `Park`, changing
    /// nothing, unless running.
    pub fn hold_for_skill(&mut self, review: SkillReview) -> Step {
        if self.running_stage().is_none() {
            return Step::Park;
        }
        let whose = if review.source == "repo" {
            "This repository supplies its own verification skill"
        } else {
            "The verification skill an earlier verify run wrote for this repository is new or changed"
        };
        let question = format!(
            "{whose}, which the verify agent would follow with your permissions: {}. Read it (and the files beside it); Approve skill to verify with it as it is now, or Stop.",
            review.path.display()
        );
        let step = self.park_stalled(question, None);
        self.skill_review = Some(review);
        step
    }

    fn park_stalled(&mut self, question: String, parked_on: Option<ParkedOn>) -> Step {
        let Some(stage) = self.running_stage() else {
            return Step::Park;
        };
        self.paused = false;
        self.parked_on = parked_on;
        self.state = RunState::NeedsYou { question, stage };
        Step::Park
    }

    /// Whether the run is parked by [`Run::stalled`]: waiting on the user
    /// with no result on its current attempt. An `ask` stores its result,
    /// so it is never a stall.
    pub fn is_stalled(&self) -> bool {
        matches!(self.state, RunState::NeedsYou { .. })
            && self.current().is_some_and(|a| a.result.is_none())
    }

    /// Whether the run is parked on an agent's `ask`: waiting on the user
    /// with an `Ask` result on its current attempt.
    pub fn is_asking(&self) -> bool {
        matches!(self.state, RunState::NeedsYou { .. })
            && matches!(
                self.current().and_then(|a| a.result.as_ref()),
                Some(StageResult::Ask { .. })
            )
    }

    /// Answer the agent's question in place: the same attempt resumes and
    /// the app types `text` into it. `Park`, changing nothing, unless
    /// [`Run::is_asking`].
    pub fn answer(&mut self, text: &str, now: &str) -> Step {
        if !self.is_asking() {
            return Step::Park;
        }
        let RunState::NeedsYou { stage, question } = self.state.clone() else {
            return Step::Park;
        };
        let Some(cur) = self.current_mut() else {
            return Step::Park;
        };
        cur.exchanges.push(Exchange {
            question,
            answer: text.to_string(),
            asked_at: cur.finished_at.take().unwrap_or_default(),
            answered_at: now.to_string(),
        });
        cur.result = None;
        self.state = RunState::Running { stage };
        Step::Answer {
            text: text.to_string(),
        }
    }

    /// Answer in a fresh attempt of the same stage, with the exchange as
    /// its note. Valid while asking, or after [`Run::answer`] when its
    /// agent never got the answer. `Park` otherwise.
    pub fn answer_fresh(&mut self, bp: &Blueprint, text: &str, now: &str) -> Step {
        let (stage, question) = if self.is_asking() {
            match &self.state {
                RunState::NeedsYou { stage, question } => (stage.clone(), question.clone()),
                _ => return Step::Park,
            }
        } else {
            let (Some(stage), Some(cur)) = (self.running_stage(), self.current()) else {
                return Step::Park;
            };
            match cur.exchanges.last() {
                Some(last) if cur.result.is_none() => (stage, last.question.clone()),
                _ => return Step::Park,
            }
        };
        if let Some(cur) = self.current_mut() {
            if cur.result.is_none() {
                cur.finished_at = Some(now.to_string());
            }
        }
        self.pending_note = Some(exchange_note(&question, text));
        self.begin(bp, &stage, now)
    }

    /// A stalled attempt's result arrived late (the user unblocked its
    /// agent): the stage is running again, so the caller can apply the
    /// result. `false`, changing nothing, for a run that is not stalled.
    pub fn resume_stalled(&mut self) -> bool {
        if !self.is_stalled() {
            return false;
        }
        let RunState::NeedsYou { stage, .. } = &self.state else {
            return false;
        };
        self.state = RunState::Running {
            stage: stage.clone(),
        };
        self.parked_on = None;
        self.skill_review = None;
        true
    }

    pub fn approve(&mut self, bp: &Blueprint, now: &str) -> Step {
        if !matches!(self.state, RunState::AwaitingApproval { .. }) {
            return Step::Park;
        }
        let next = match self.current().and_then(|a| a.result.as_ref()) {
            Some(StageResult::Done { next: Some(n), .. }) => n.clone(),
            _ => return Step::Park,
        };
        // A plan of one item is built as one pull request, never split into
        // a single item. One that does not read still splits, which fails
        // the stage and tells the planner why.
        if self.awaits_split_approval(bp)
            && self.awaiting_plan_items(bp).is_none_or(|i| i.len() > 1)
        {
            return Step::Split;
        }
        self.route(bp, &next, now)
    }

    /// Approve an idea's plan without splitting it: the idea goes on to the
    /// plan's next stage as one run, with the plan as context, and ends in
    /// one pull request. `Park`, changing nothing, unless an idea awaits
    /// approval of a split stage.
    pub fn approve_as_one(&mut self, bp: &Blueprint, now: &str) -> Step {
        if !self.awaits_split_approval(bp) {
            return Step::Park;
        }
        let next = match self.current().and_then(|a| a.result.as_ref()) {
            Some(StageResult::Done { next: Some(n), .. }) => n.clone(),
            _ => return Step::Park,
        };
        self.route(bp, &next, now)
    }

    /// Whether this run is an idea (not an item) waiting for approval of a
    /// split stage: its plan, which approving splits into item runs.
    pub fn awaits_split_approval(&self, bp: &Blueprint) -> bool {
        self.parent.is_none() && self.awaiting_split(bp).is_some()
    }

    /// The items of the plan an idea waits on ([`Run::awaits_split_approval`]),
    /// when they read; `None` otherwise.
    pub fn awaiting_plan_items(&self, bp: &Blueprint) -> Option<Vec<PlanItem>> {
        if !self.awaits_split_approval(bp) {
            return None;
        }
        match self.current().and_then(|a| a.result.as_ref()) {
            Some(StageResult::Done { outputs, .. }) => split_items(outputs).ok(),
            _ => None,
        }
    }

    /// Why the plan is several pull requests and not one: the trimmed
    /// `split_reason` output of the latest Done attempt of a split stage,
    /// when it is given and not blank. A workflow that does not ask for it,
    /// or a run saved before it existed, has none.
    pub fn split_reason(&self, bp: &Blueprint) -> Option<String> {
        self.attempts
            .iter()
            .rev()
            .filter(|a| bp.stage(&a.stage).is_some_and(|s| s.split.is_some()))
            .find_map(|a| match &a.result {
                Some(StageResult::Done { outputs, .. }) => Some(outputs),
                _ => None,
            })?
            .get("split_reason")
            .filter(|v| !v.is_null())
            .map(value_text)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The stage awaiting approval and its split target, when it splits.
    fn awaiting_split(&self, bp: &Blueprint) -> Option<(String, String)> {
        let RunState::AwaitingApproval { stage } = &self.state else {
            return None;
        };
        let target = bp.stage(stage)?.split.clone()?;
        Some((stage.clone(), target))
    }

    /// Split an idea whose split stage was approved ([`Step::Split`]) into
    /// its item runs, in plan order, and make it `Split`. Each item starts
    /// at the split target with no attempt and every approval off; item 1
    /// is `Queued`, item k waits on item k-1. A plan with no items, more
    /// than [`MAX_ITEMS`] or unreadable items fails the stage, so Retry runs
    /// it again. `Err`, changing nothing, unless an idea awaits approval of
    /// a split stage.
    pub fn split(
        &mut self,
        bp: &Blueprint,
        now: &str,
        new_id: &dyn Fn(u32) -> String,
    ) -> Result<Vec<Run>, String> {
        let Some((stage, _)) = self.awaiting_split(bp).filter(|_| self.parent.is_none()) else {
            return Err("the run is not waiting for a plan's approval".to_string());
        };
        let items = match self.current().and_then(|a| a.result.as_ref()) {
            Some(StageResult::Done { outputs, .. }) => split_items(outputs),
            _ => Err("the plan's items could not be read".to_string()),
        };
        let items = match items {
            Ok(items) => items,
            Err(problem) => {
                self.paused = false;
                self.fail(&stage, problem.clone());
                return Err(problem);
            }
        };
        let inherited: BTreeMap<String, String> = bp
            .stages
            .keys()
            .filter_map(|name| {
                let lines = self
                    .latest_done_lines(name)
                    .or_else(|| self.inherited.get(name).cloned())?;
                Some((name.clone(), lines))
            })
            .collect();
        let approvals: BTreeMap<String, bool> =
            bp.stages.keys().map(|name| (name.clone(), false)).collect();
        let runs = items
            .iter()
            .zip(1u32..)
            .map(|(item, k)| Run {
                id: new_id(k),
                task_id: self.task_id.clone(),
                request: item_request(item),
                blueprint: self.blueprint.clone(),
                created_at: now.to_string(),
                state: if k == 1 {
                    RunState::Queued {
                        since: now.to_string(),
                    }
                } else {
                    RunState::Held { on: k - 1 }
                },
                attempts: Vec::new(),
                pending_note: None,
                approvals: approvals.clone(),
                snapshot_late: false,
                paused: false,
                extra_rounds: BTreeMap::new(),
                attempts_at_retry: 0,
                parent: Some(self.id.clone()),
                item: Some(k),
                inherited: inherited.clone(),
                idea_request: Some(self.request.clone()),
                base: None,
                cut_from: None,
                limit_streak: 0,
                limit_continued_at: None,
                parked_on: None,
                held: None,
                skill_review: None,
                linear_posted: Vec::new(),
            marked_done_at: None,
                // The worktree is the idea's: so is what its git config
                // must stay.
                git_config: self.git_config.clone(),
                git_config_refused_at: None,
            })
            .collect::<Vec<_>>();
        self.paused = false;
        self.state = RunState::Split {
            items: runs.len() as u32,
        };
        Ok(runs)
    }

    /// The stage an item run starts at: the split target of the idea's
    /// split stage (the one whose outputs it inherited).
    fn item_start(&self, bp: &Blueprint) -> Option<String> {
        self.item?;
        let splits = || bp.stages.values().filter(|s| s.split.is_some());
        splits()
            .find(|s| self.inherited.contains_key(&s.name))
            .or_else(|| splits().next())
            .and_then(|s| s.split.clone())
    }

    /// The stage a run that has not started begins with: an item's split
    /// target, else the blueprint's start.
    fn first_stage(&self, bp: &Blueprint) -> String {
        self.item_start(bp).unwrap_or_else(|| bp.start.clone())
    }

    /// Start a `Queued` run that has no attempt yet at its first stage (an
    /// item's split target, else the blueprint's start). `Park`, changing
    /// nothing, unless queued.
    pub fn start_queued(&mut self, bp: &Blueprint, now: &str) -> Step {
        if !matches!(self.state, RunState::Queued { .. }) {
            return Step::Park;
        }
        let stage = self.first_stage(bp);
        self.begin(bp, &stage, now)
    }

    /// The attempt a `Queued` run was about to start when it was queued:
    /// the current one, while it has no result.
    fn queued_attempt(&self) -> Option<&StageAttempt> {
        self.current().filter(|a| a.result.is_none())
    }

    /// The stage a `Queued` or `Held` run starts at once it goes on: that
    /// of the attempt it was queued on, else its first stage (where
    /// [`Run::start_queued`] begins).
    pub fn waiting_stage(&self, bp: &Blueprint) -> String {
        match self.queued_attempt() {
            Some(a) => a.stage.clone(),
            None => self.first_stage(bp),
        }
    }

    /// Start a `Queued` run now that a slot is free. A run queued on an
    /// attempt it had begun (it has no result) starts that attempt, now;
    /// any other starts as [`Run::start_queued`] does. `Park`, changing
    /// nothing, unless queued.
    pub fn dequeue(&mut self, bp: &Blueprint, now: &str) -> Step {
        if !matches!(self.state, RunState::Queued { .. }) {
            return Step::Park;
        }
        let Some((stage, attempt)) = self.queued_attempt().map(|a| (a.stage.clone(), a.attempt))
        else {
            return self.start_queued(bp, now);
        };
        let Some(foreman) = bp.stage(&stage).map(|s| bp.is_foreman(s)) else {
            let reason = format!("unknown stage {stage:?}");
            self.finish_current(
                StageResult::Fail {
                    reason: reason.clone(),
                },
                now,
            );
            return self.fail(&stage, reason);
        };
        if let Some(cur) = self.current_mut() {
            cur.started_at = now.to_string();
        }
        self.state = RunState::Running {
            stage: stage.clone(),
        };
        if foreman {
            Step::Foreman { stage }
        } else {
            Step::Start { stage, attempt }
        }
    }

    /// Stop this idea: it becomes `Failed` with [`STOPPED_REASON`] at its
    /// split stage. Of its items in `items` (which may hold other ideas'),
    /// the one running, waiting on the user or queued is stopped as
    /// [`Run::stop`] does, and each held one is marked [`STOPPED_REASON`] at
    /// the stage it would start at; completed and failed items are left
    /// alone.
    /// `false`, changing nothing, unless the idea is `Split`.
    pub fn stop_idea(&mut self, items: &mut [Run], bp: &Blueprint, now: &str) -> bool {
        if !matches!(self.state, RunState::Split { .. }) {
            return false;
        }
        self.stop_chain_items(items, bp, now);
        let stage = self.current().map(|a| a.stage.clone()).unwrap_or_default();
        self.paused = false;
        self.fail(&stage, STOPPED_REASON.to_string());
        true
    }

    /// Stop this idea's items in `items` (which may hold other ideas'), as
    /// [`Run::stop_idea`] does: the one running, waiting on the user or
    /// queued is stopped as [`Run::stop`] does, and each held one is marked
    /// [`STOPPED_REASON`] at the stage it would start at; completed and
    /// failed items are left alone. Whether any item changed.
    pub fn stop_chain_items(&self, items: &mut [Run], bp: &Blueprint, now: &str) -> bool {
        let mut changed = false;
        for run in items
            .iter_mut()
            .filter(|r| r.parent.as_ref() == Some(&self.id))
        {
            match run.state {
                RunState::Running { .. }
                | RunState::AwaitingApproval { .. }
                | RunState::NeedsYou { .. }
                | RunState::Limited { .. }
                | RunState::Queued { .. } => {
                    run.stop(bp, now);
                    changed = true;
                }
                RunState::Held { .. } => {
                    let stage = run.waiting_stage(bp);
                    run.paused = false;
                    run.fail(&stage, STOPPED_REASON.to_string());
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }

    /// Retry this stopped idea: the chain resumes at its first item that
    /// did not complete, as [`Run::retry_item`] does, and the idea is
    /// `Split` again; it never re-plans. `Park`, changing nothing, unless
    /// the idea is stopped and that item can be retried.
    pub fn retry_idea(
        &mut self,
        items: &mut [Run],
        bp: &Blueprint,
        note: Option<&str>,
        now: &str,
    ) -> Step {
        if !self.is_stopped() {
            return Step::Park;
        }
        let own = || items.iter().filter(|r| r.parent.as_ref() == Some(&self.id));
        let count = own().count() as u32;
        let Some(first) = own()
            .filter(|r| r.state != RunState::Completed)
            .filter_map(|r| r.item)
            .min()
        else {
            return Step::Park;
        };
        let step = Run::retry_item(items, &self.id, first, bp, note, now);
        if step != Step::Park {
            self.state = RunState::Split { items: count };
        }
        step
    }

    /// Retry item `item` of idea `idea` (its run id; `items` may hold other
    /// ideas' items): a stopped or failed item that had started retries as
    /// [`Run::retry`] does; one stopped before it started begins its first
    /// stage (with `note`). The idea's items after it that are waiting or
    /// stopped wait on the one before them again. `Park`, changing nothing,
    /// unless that item can be retried and every item of the idea before it
    /// completed (the chain resumes in order).
    pub fn retry_item(
        items: &mut [Run],
        idea: &str,
        item: u32,
        bp: &Blueprint,
        note: Option<&str>,
        now: &str,
    ) -> Step {
        let of_idea = |r: &Run| r.parent.as_deref() == Some(idea);
        let in_order = items
            .iter()
            .filter(|r| of_idea(r) && r.item.is_some_and(|k| k < item))
            .all(|r| r.state == RunState::Completed);
        if !in_order {
            return Step::Park;
        }
        let Some(run) = items
            .iter_mut()
            .find(|r| of_idea(r) && r.item == Some(item))
        else {
            return Step::Park;
        };
        let step = if run.attempts.is_empty() {
            if !matches!(run.state, RunState::Failed { .. }) {
                return Step::Park;
            }
            run.pending_note = note.map(str::to_string);
            let stage = run.first_stage(bp);
            run.begin(bp, &stage, now)
        } else {
            run.retry(bp, note, now)
        };
        if step == Step::Park {
            return step;
        }
        for run in items.iter_mut().filter(|r| of_idea(r)) {
            let Some(k) = run.item.filter(|k| *k > item) else {
                continue;
            };
            let waiting = matches!(run.state, RunState::Queued { .. } | RunState::Held { .. });
            if waiting || run.is_stopped() {
                run.state = RunState::Held { on: k - 1 };
            }
        }
        step
    }

    pub fn send_feedback(&mut self, bp: &Blueprint, text: &str, now: &str) -> Step {
        let RunState::AwaitingApproval { stage } = self.state.clone() else {
            return Step::Park;
        };
        self.pending_note = Some(text.to_string());
        self.begin(bp, &stage, now)
    }

    /// Answer the open questions of the stage awaiting approval: the
    /// answers are kept on its attempt, and the stage runs again with them
    /// (and `note`) as its feedback, as [`Run::send_feedback`] does. `Park`,
    /// changing nothing, unless awaiting approval.
    pub fn send_answers(
        &mut self,
        bp: &Blueprint,
        answers: Vec<ReviewAnswer>,
        note: Option<&str>,
        now: &str,
    ) -> Step {
        if !matches!(self.state, RunState::AwaitingApproval { .. }) {
            return Step::Park;
        }
        let text = answers_feedback(&answers, note);
        if let Some(cur) = self.current_mut() {
            cur.review_answers = answers;
        }
        self.send_feedback(bp, &text, now)
    }

    /// Approve with every open question answered by its recommendation;
    /// the answers are kept on the approved attempt. `Park`, changing
    /// nothing, when an answer is not the recommendation or the run cannot
    /// be approved.
    pub fn approve_with(&mut self, bp: &Blueprint, answers: Vec<ReviewAnswer>, now: &str) -> Step {
        let approvable = matches!(self.state, RunState::AwaitingApproval { .. })
            && matches!(
                self.current().and_then(|a| a.result.as_ref()),
                Some(StageResult::Done { next: Some(_), .. })
            );
        if !approvable || answers.iter().any(|a| !a.recommended) {
            return Step::Park;
        }
        if let Some(cur) = self.current_mut() {
            cur.review_answers = answers;
        }
        self.approve(bp, now)
    }

    pub fn retry(&mut self, bp: &Blueprint, note: Option<&str>, now: &str) -> Step {
        let stage = match &self.state {
            // A limited run is retried by the app when its agent's tab is
            // gone at the reset.
            RunState::NeedsYou { stage, .. }
            | RunState::Failed { stage, .. }
            | RunState::Limited { stage, .. } => stage.clone(),
            _ => return Step::Park,
        };
        // An answer given in place that the agent never acted on goes to
        // the new attempt, as it does when answered in a fresh one. An
        // attempt a usage limit cut short did none of its work: the fresh
        // one is told all it was (its note, then every answer), which for
        // an attempt that moved agents ([`Run::switch_agent`]) is what it
        // carried over.
        let limited = matches!(self.state, RunState::Limited { .. });
        let answered = self.current().filter(|a| a.stage == stage).and_then(|a| {
            if limited {
                carried_note(bp, a)
            } else {
                a.exchanges.last().map(|x| exchange_note(&x.question, &x.answer))
            }
        });
        self.pending_note = note.map(str::to_string).or(answered);
        // A limited attempt that had moved to another agent
        // ([`Run::switch_agent`]) starts over on that agent: the one whose
        // limit it waited out.
        let switch = match &self.state {
            RunState::Limited { .. } => self
                .current()
                .filter(|a| a.stage == stage)
                .and_then(|a| a.switch.clone()),
            _ => None,
        };
        // A Retry at the stage's cap would fail at once, so it grants one
        // more round; below the cap it grants nothing.
        if let Some(s) = bp.stage(&stage) {
            if self
                .round_limit(s)
                .is_some_and(|limit| self.attempts_of(&stage) >= limit)
            {
                let extra = self.extra_rounds.entry(stage.clone()).or_insert(0);
                *extra = extra.saturating_add(1);
            }
        }
        // A failed (or stopped) conflict stage left no rebase behind, the
        // app aborted it: the catch-up stage it came from runs again, so
        // the conflict stage starts over on a fresh one. A stage waiting on
        // the user or a limit kept its rebase, and starts again itself.
        let start = match &self.state {
            RunState::Failed { .. } => bp.conflict_source(&stage).unwrap_or(&stage).to_string(),
            _ => stage,
        };
        self.attempts_at_retry = self.attempts.len();
        self.limit_streak = 0;
        self.limit_continued_at = None;
        self.parked_on = None;
        self.skill_review = None;
        let step = self.begin(bp, &start, now);
        if let (Step::Start { .. }, Some(cur)) = (&step, self.current_mut()) {
            cur.switch = switch;
        }
        step
    }

    /// Hold the run: its running stage's attempt finishes (an existing
    /// result is kept, else it is Done, routed to the end, with no
    /// outputs), the run is `Completed` and carries `reason` (one of the
    /// `HOLD_` reasons) in `held`. Being completed, it takes no slot and
    /// the chain of its idea goes on past it. `Park`, changing nothing,
    /// unless running.
    pub fn hold(&mut self, reason: &str, now: &str) -> Step {
        if self.running_stage().is_none() {
            return Step::Park;
        }
        if let Some(cur) = self.current_mut() {
            if cur.result.is_none() {
                cur.result = Some(StageResult::Done {
                    next: Some(END.to_string()),
                    outputs: BTreeMap::new(),
                });
            }
            if cur.finished_at.is_none() {
                cur.finished_at = Some(now.to_string());
            }
        }
        self.paused = false;
        self.limit_streak = 0;
        self.parked_on = None;
        self.skill_review = None;
        self.held = Some(reason.to_string());
        self.state = RunState::Completed;
        Step::Finish
    }

    /// Clear the run's hold (Mark ready and Dismiss); it stays completed.
    pub fn release_hold(&mut self) {
        self.held = None;
    }

    /// Retry a held run: the hold is cleared and the blueprint's verify
    /// stage runs again, as [`Run::retry`] does (one more round when it is
    /// at its cap). `Park`, changing nothing, unless the run is completed
    /// and held and `bp` has a verify stage.
    pub fn retry_held(&mut self, bp: &Blueprint, now: &str) -> Step {
        if self.state != RunState::Completed || self.held.is_none() {
            return Step::Park;
        }
        let Some(stage) = bp.verify_stage().and_then(|v| bp.stage(v)) else {
            return Step::Park;
        };
        let name = stage.name.clone();
        if self
            .round_limit(stage)
            .is_some_and(|limit| self.attempts_of(&name) >= limit)
        {
            *self.extra_rounds.entry(name.clone()).or_insert(0) += 1;
        }
        self.held = None;
        self.pending_note = None;
        self.attempts_at_retry = self.attempts.len();
        self.limit_streak = 0;
        self.limit_continued_at = None;
        self.parked_on = None;
        self.skill_review = None;
        self.begin(bp, &name, now)
    }

    /// Verify again from the handoff (a `deliver` stage that is running),
    /// because the branch changed since the last verify: the handoff
    /// attempt finishes, Done and routed to the verify stage with no
    /// outputs, and a new verify attempt begins. `None`, changing nothing,
    /// when the verify stage is at its round cap, or when fewer than
    /// [`REVERIFY_LAP`] attempts remain under the run-wide cap
    /// ([`MAX_ATTEMPTS`], counted from the last Retry), so the lap would
    /// fail the run before reaching the handoff (in both cases the caller
    /// holds the run, [`HOLD_CHANGED`]); also when `bp` has no verify
    /// stage, or the run is not at a handoff.
    pub fn reverify(&mut self, bp: &Blueprint, now: &str) -> Option<Step> {
        let at_handoff = self.running_stage().is_some_and(|s| {
            bp.stage(&s)
                .is_some_and(|st| bp.is_foreman(st) && st.does == Some(ForemanJob::Deliver))
        });
        if !at_handoff {
            return None;
        }
        let verify = bp.stage(bp.verify_stage()?)?;
        let name = verify.name.clone();
        if self
            .round_limit(verify)
            .is_some_and(|limit| self.attempts_of(&name) >= limit)
        {
            return None;
        }
        let used = self.attempts.len().saturating_sub(self.attempts_at_retry);
        if MAX_ATTEMPTS.saturating_sub(used) < REVERIFY_LAP {
            return None;
        }
        self.finish_current(
            StageResult::Done {
                next: Some(name.clone()),
                outputs: BTreeMap::new(),
            },
            now,
        );
        Some(self.begin(bp, &name, now))
    }

    pub fn foreman_done(
        &mut self,
        bp: &Blueprint,
        outcome: Option<&str>,
        outputs: BTreeMap<String, serde_json::Value>,
        now: &str,
    ) -> Step {
        let Some(stage_name) = self.running_stage() else {
            return Step::Park;
        };
        let Some(stage) = bp.stage(&stage_name) else {
            return self.fail(&stage_name, format!("unknown stage {stage_name:?}"));
        };
        let route = match outcome {
            // A catch-up stage's plain route: its conditional one is only
            // for its conflict outcome, wherever it sits in the list. Any
            // other stage takes its first route.
            None if stage.does == Some(ForemanJob::SyncBase) => stage
                .to
                .iter()
                .find(|r| r.when.is_none())
                .or_else(|| stage.to.first()),
            None => stage.to.first(),
            Some(o) => stage
                .to
                .iter()
                .find(|r| r.when.as_deref() == Some(o))
                .or_else(|| {
                    // A catch-up stage's conflict route is its one route
                    // with a `when`, whatever the text says.
                    (stage.does == Some(ForemanJob::SyncBase) && o == CONFLICT)
                        .then(|| stage.to.iter().find(|r| r.when.is_some()))
                        .flatten()
                }),
        };
        let Some(next) = route.map(|r| r.stage.clone()) else {
            return match outcome {
                Some(o) => {
                    let reason = format!("{stage_name} has no route for outcome {o}");
                    self.finish_current(
                        StageResult::Fail {
                            reason: reason.clone(),
                        },
                        now,
                    );
                    self.fail(&stage_name, reason)
                }
                None => self.fail(&stage_name, format!("unknown stage {stage_name:?}")),
            };
        };
        self.finish_current(
            StageResult::Done {
                next: Some(next.clone()),
                outputs,
            },
            now,
        );
        // An app stage marked for approval waits for it after its job, as
        // an agent stage does after its result.
        if bp.question_stage.is_none() && self.needs_approval(stage) {
            self.state = RunState::AwaitingApproval { stage: stage_name };
            return Step::Park;
        }
        self.route(bp, &next, now)
    }

    pub fn foreman_failed(&mut self, reason: &str, now: &str) -> Step {
        let Some(stage_name) = self.running_stage() else {
            return Step::Park;
        };
        self.finish_current(
            StageResult::Fail {
                reason: reason.to_string(),
            },
            now,
        );
        self.fail(&stage_name, reason.to_string())
    }

    /// End the run from its running app stage, whatever the stage's routes:
    /// its attempt is Done, routed to the end with `outputs`, and the run is
    /// `Completed` (not held), so an item's chain goes on past it. For work
    /// that finished outside the run, such as its PR merged by hand while
    /// CI was watched. `Park`, changing nothing, unless running.
    pub fn foreman_end(&mut self, outputs: BTreeMap<String, serde_json::Value>, now: &str) -> Step {
        if self.running_stage().is_none() {
            return Step::Park;
        }
        self.finish_current(
            StageResult::Done {
                next: Some(END.to_string()),
                outputs,
            },
            now,
        );
        self.paused = false;
        self.limit_streak = 0;
        self.parked_on = None;
        self.skill_review = None;
        self.state = RunState::Completed;
        Step::Finish
    }
}

/// The branch item `k` (1-based) of an idea on `task_branch` works on:
/// `<task branch>-<k>`.
pub fn item_branch(task_branch: &str, k: u32) -> String {
    format!("{task_branch}-{k}")
}

/// The run to queue now that item `finished` of idea `idea` (its run id)
/// completed: the idea's next item, when it is held. `None` when that item
/// has not completed, was the last, or the next is not waiting. `items` may
/// hold other ideas' items.
pub fn chain_release(items: &[Run], idea: &str, finished: u32) -> Option<String> {
    let of_idea = |r: &&Run| r.parent.as_deref() == Some(idea);
    let completed = items
        .iter()
        .filter(of_idea)
        .any(|r| r.item == Some(finished) && r.state == RunState::Completed);
    let next = items
        .iter()
        .filter(of_idea)
        .find(|r| r.item == Some(finished + 1) && matches!(r.state, RunState::Held { .. }))?;
    completed.then(|| next.id.clone())
}

/// Release the item after item `finished` of idea `idea` (its run id), as
/// [`chain_release`] picks it: it is queued (at `now`), and every later
/// item of the idea still held waits on the item just before it again, as
/// after the split. The released item's id;
/// `None`, changing nothing, when none is released. `items` may hold other
/// ideas' items.
pub fn chain_advance(items: &mut [Run], idea: &str, finished: u32, now: &str) -> Option<String> {
    let next = chain_release(items, idea, finished)?;
    let released = finished + 1;
    for run in items
        .iter_mut()
        .filter(|r| r.parent.as_deref() == Some(idea))
    {
        if run.id == next {
            run.state = RunState::Queued {
                since: now.to_string(),
            };
        } else if matches!(run.state, RunState::Held { .. }) {
            if let Some(k) = run.item.filter(|&k| k > released) {
                run.state = RunState::Held { on: k - 1 };
            }
        }
    }
    Some(next)
}

/// Item `failed` of idea `idea` (its run id) failed or waits for the owner:
/// every queued or held item of the idea after it waits on it. Items before
/// it, items that are running, completed or failed, and other ideas' items
/// (`items` may hold them) are left alone.
pub fn chain_hold(items: &mut [Run], idea: &str, failed: u32) {
    for run in items.iter_mut() {
        let after = run.parent.as_deref() == Some(idea) && run.item.is_some_and(|k| k > failed);
        if after && matches!(run.state, RunState::Queued { .. } | RunState::Held { .. }) {
            run.state = RunState::Held { on: failed };
        }
    }
}

/// The note a new attempt gets for a question its stage asked and the
/// answer given.
/// What `a` was told: the owner's note it began with, then the answers it
/// was given in place, for a fresh attempt that takes its place. The note
/// is the `feedback` input when that is a field rather than another stage's
/// outputs (a stage may be named `feedback`), else the `note` input.
fn carried_note(bp: &Blueprint, a: &StageAttempt) -> Option<String> {
    let feedback = a
        .inputs
        .get("feedback")
        .filter(|f| *f != "(none)" && !bp.stages.contains_key("feedback"));
    let carried: Vec<String> = feedback
        .or_else(|| a.inputs.get("note"))
        .cloned()
        .into_iter()
        .chain(a.exchanges.iter().map(|x| exchange_note(&x.question, &x.answer)))
        .collect();
    (!carried.is_empty()).then(|| carried.join("\n\n"))
}

fn exchange_note(question: &str, answer: &str) -> String {
    format!("You asked: {question}\nThe answer: {answer}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blueprint::Blueprint;
    use crate::result::StageResult;
    use std::collections::BTreeMap;

    const T: &str = "2026-11-26T10:00:00Z";

    fn done(next: &str, outputs: &[(&str, &str)]) -> StageResult {
        StageResult::Done {
            next: (!next.is_empty()).then(|| next.to_string()),
            outputs: outputs
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect(),
        }
    }

    #[test]
    fn autonomous_questions_resume_the_asking_stage_after_reload() {
        let bp = Blueprint::builtin_named("Autonomous Request to PR").unwrap();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), T);
        let ask = StageResult::Ask { question: "Which separator?".into() };
        assert_eq!(run.apply_result(&bp, ask.clone(), T), Step::Start { stage: "answer_question".into(), attempt: 1 });
        let answer = run.current().unwrap();
        assert_eq!(answer.inputs["asking_stage"], "triage");
        assert_eq!(answer.inputs["question"], "Which separator?");
        assert_eq!(answer.inputs["request"], "Add CSV export");
        assert_eq!(run.attempts[0].result.as_ref(), Some(&ask));
        let bp = Blueprint::from_folder(&bp.to_folder()).unwrap();
        let mut run: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(run.apply_result(&bp, done("end", &[("answer", "Use commas, matching the existing exporter.")]), T), Step::Start { stage: "triage".into(), attempt: 2 });
        let note = &run.current().unwrap().inputs["note"];
        assert!(note.contains("Which separator?") && note.contains("Use commas"));
        assert!(!run.is_asking());
    }

    #[test]
    fn autonomous_answer_stage_cannot_ask_for_another_agent() {
        let bp = Blueprint::builtin_named("Autonomous Request to PR").unwrap();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, StageResult::Ask { question: "Which separator?".into() }, T);
        let step = run.apply_result(&bp, StageResult::Ask { question: "Which RFC?".into() }, T);
        assert_eq!(step, Step::Fail);
        assert!(matches!(run.state, RunState::Failed { stage, reason } if stage == "answer_question" && reason.contains("Which RFC?")));
    }

    #[test]
    fn autonomous_spec_questions_route_to_the_second_agent_and_the_run_finishes() {
        let bp = Blueprint::builtin_named("Autonomous Request to PR").unwrap();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), T);
        let result = |stage: &str, next: &str, questions: &str| StageResult::Done {
            next: Some(next.into()),
            outputs: bp.stage(stage).unwrap().outputs.iter().map(|field| {
                let value = if field.name == "open_questions" { questions } else { "test output" };
                (field.name.clone(), value.into())
            }).collect(),
        };
        assert!(matches!(run.apply_result(&bp, result("triage", "spec", "[]"), T), Step::Start { stage, .. } if stage == "spec"));
        assert!(matches!(run.apply_result(&bp, result("spec", "plan", r#"[{"question":"Which separator?"}]"#), T), Step::Start { stage, .. } if stage == "answer_question"));
        assert!(matches!(run.apply_result(&bp, done("end", &[("answer", "Use commas.")]), T), Step::Start { stage, .. } if stage == "spec"));
        for (stage, next) in [("spec", "plan"), ("plan", "implement"), ("implement", "verify")] {
            assert!(matches!(run.apply_result(&bp, result(stage, next, "[]"), T), Step::Start { stage, .. } if stage == next));
        }
        assert_eq!(run.apply_result(&bp, result("verify", "handoff", "[]"), T), Step::Foreman { stage: "handoff".into() });
        assert_eq!(run.foreman_done(&bp, None, BTreeMap::new(), T), Step::Finish);
        assert_eq!(run.state, RunState::Completed);
    }

    fn triage(next: &str) -> StageResult {
        done(
            next,
            &[
                ("goal", "change"),
                ("complexity", "small"),
                ("spec", "no"),
                ("answer", "none"),
            ],
        )
    }

    fn implement_done() -> StageResult {
        done(
            "",
            &[
                ("summary", "s"),
                ("checks", "c"),
                ("pr_title", "t"),
                ("pr_body", "b"),
            ],
        )
    }

    /// A verify that found no UI change, routed on by default.
    fn verify_done(next: &str) -> StageResult {
        done(
            next,
            &[
                ("ui_change", "no: a typo in a comment"),
                ("works", "works"),
                ("proof", "[]"),
                ("problems", "[]"),
                ("risk", "low"),
                ("risk_report", "r"),
                ("gotchas", "[]"),
            ],
        )
    }

    fn spec_done() -> StageResult {
        done(
            "implement",
            &[
                ("spec_path", "docs/spec.md"),
                ("decisions", "d"),
                ("open_questions", "[]"),
            ],
        )
    }

    #[test]
    fn start_begins_triage_with_the_request_as_input() {
        let bp = Blueprint::builtin();
        let (run, step) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 1
            }
        );
        assert_eq!(run.current().unwrap().inputs["request"], "Add CSV export");
        assert!(run.is_active());
    }

    #[test]
    fn small_change_goes_triage_implement_verify_handoff_end() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Fix typo", &bp, BTreeMap::new(), T);
        let step = run.apply_result(&bp, triage("implement"), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "implement".into(),
                attempt: 1
            }
        );
        assert!(run.current().unwrap().inputs["triage"].contains("goal: change"));
        let step = run.apply_result(&bp, implement_done(), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "verify".into(),
                attempt: 1
            }
        );
        assert!(run.current().unwrap().inputs["implement"].contains("pr_title: t"));
        let step = run.apply_result(&bp, verify_done(""), T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "handoff".into()
            }
        );
        // The handoff's report is the stage before it: verify.
        assert!(run.current().unwrap().inputs["report"].contains("risk: low"));
        let step = run.foreman_done(
            &bp,
            None,
            BTreeMap::from([("pr_url".into(), serde_json::json!("u"))]),
            T,
        );
        assert_eq!(step, Step::Finish);
        assert_eq!(run.state, RunState::Completed);
        assert!(!run.is_active());
        assert!(run.current().is_some());
    }

    #[test]
    fn spec_stage_parks_for_approval_then_approve_starts_implement() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add export", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        let step = run.apply_result(&bp, spec_done(), T);
        assert_eq!(step, Step::Park);
        assert_eq!(
            run.state,
            RunState::AwaitingApproval {
                stage: "spec".into()
            }
        );
        let step = run.approve(&bp, T);
        assert_eq!(
            step,
            Step::Start {
                stage: "implement".into(),
                attempt: 1
            }
        );
        assert!(run.current().unwrap().inputs["spec"].contains("spec_path: docs/spec.md"));
        // approving again from Running changes nothing
        let before = run.clone();
        assert_eq!(run.approve(&bp, T), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn feedback_reruns_spec_with_the_feedback_input() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add export", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        run.apply_result(&bp, spec_done(), T);
        let step = run.send_feedback(&bp, "Put it in the View menu", T);
        assert_eq!(
            step,
            Step::Start {
                stage: "spec".into(),
                attempt: 2
            }
        );
        let cur = run.current().unwrap();
        assert_eq!(cur.attempt, 2);
        assert_eq!(cur.inputs["feedback"], "Put it in the View menu");
        assert!(!cur.inputs.contains_key("note"));
        assert_eq!(run.pending_note, None);
    }

    #[test]
    fn next_outside_the_routes_gets_one_correction_naming_the_allowed_stages() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let step = run.apply_result(&bp, triage("nowhere"), T);
        match step {
            Step::Correct { message } => {
                assert!(message.contains("spec"));
                assert!(message.contains("implement"));
                assert!(message.contains("handoff"));
            }
            other => panic!("expected Correct, got {other:?}"),
        }
        assert_eq!(run.current().unwrap().corrections, 1);
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "triage".into()
            }
        );
        // missing next with several routes is invalid too
        let (mut run, _) = Run::start("r2", "t1", "x", &bp, BTreeMap::new(), T);
        assert!(matches!(
            run.apply_result(&bp, triage(""), T),
            Step::Correct { .. }
        ));
    }

    #[test]
    fn missing_output_gets_a_correction_naming_it() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let r = done("implement", &[("goal", "change")]);
        match run.apply_result(&bp, r, T) {
            Step::Correct { message } => assert!(message.contains("complexity")),
            other => panic!("expected Correct, got {other:?}"),
        }
    }

    #[test]
    fn second_bad_result_fails_the_run() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("nowhere"), T);
        let step = run.apply_result(&bp, triage("nowhere"), T);
        assert_eq!(step, Step::Fail);
        match &run.state {
            RunState::Failed { stage, reason } => {
                assert_eq!(stage, "triage");
                assert!(
                    reason.starts_with("the agent's result was still invalid after a correction: ")
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn single_route_stage_defaults_next() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("implement"), T);
        // implement has one route, so no `next` needed (covered) and a stored next is filled in
        run.apply_result(&bp, implement_done(), T);
        let prev = &run.attempts[1];
        assert!(
            matches!(&prev.result, Some(StageResult::Done { next: Some(n), .. }) if n == "verify")
        );
        assert_eq!(prev.finished_at.as_deref(), Some(T));
    }

    #[test]
    fn ask_parks_and_retry_carries_the_answer_as_a_note() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let step = run.apply_result(
            &bp,
            StageResult::Ask {
                question: "Which menu?".into(),
            },
            T,
        );
        assert_eq!(step, Step::Park);
        assert_eq!(
            run.state,
            RunState::NeedsYou {
                stage: "triage".into(),
                question: "Which menu?".into()
            }
        );
        assert!(run.is_active());
        let step = run.retry(&bp, Some("Use the View menu"), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        assert_eq!(run.current().unwrap().inputs["note"], "Use the View menu");
    }

    #[test]
    fn fail_result_fails_the_run_and_retry_restarts_the_stage() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let step = run.apply_result(
            &bp,
            StageResult::Fail {
                reason: "no repo".into(),
            },
            T,
        );
        assert_eq!(step, Step::Fail);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "triage".into(),
                reason: "no repo".into()
            }
        );
        assert!(!run.is_active());
        let step = run.retry(&bp, None, T);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
    }

    #[test]
    fn unreadable_result_gets_one_correction_then_fails() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        match run.apply_unreadable("expected value at line 1", T) {
            Step::Correct { message } => assert!(message.contains("expected value at line 1")),
            other => panic!("expected Correct, got {other:?}"),
        }
        assert_eq!(
            run.apply_unreadable("expected value at line 1", T),
            Step::Fail
        );
        assert!(matches!(run.state, RunState::Failed { .. }));
    }

    #[test]
    fn stalled_parks_with_a_question_naming_the_stage() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        assert_eq!(run.stalled(StallCause::NoResult, T), Step::Park);
        assert_eq!(
            run.state,
            RunState::NeedsYou {
                stage: "triage".into(),
                question: "The triage agent stopped without writing its result.".into()
            }
        );
        assert!(run.is_stalled());
    }

    fn login_park() -> ParkedOn {
        ParkedOn {
            cause: "login".into(),
            agent: "codex".into(),
        }
    }

    #[test]
    fn hold_for_skill_parks_with_the_review_until_retried() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let review = SkillReview {
            source: "repo".into(),
            path: "/wt/.agents/skills/verification/SKILL.md".into(),
            fingerprint: "ab".into(),
        };
        assert_eq!(run.hold_for_skill(review.clone()), Step::Park);
        assert!(run.is_stalled());
        assert_eq!(run.skill_review, Some(review.clone()));
        let RunState::NeedsYou { question, .. } = &run.state else { panic!("{:?}", run.state) };
        assert!(question.contains("/wt/.agents/skills/verification/SKILL.md"), "{question}");
        assert!(question.contains("own verification skill"), "{question}");
        // Kept, through serde.
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back.skill_review, Some(review));
        // Retry moves on, and the review goes.
        assert!(matches!(run.retry(&bp, None, T), Step::Start { .. }));
        assert_eq!(run.skill_review, None);
        // Not running: nothing changes.
        run.stop(&bp, T);
        let before = run.clone();
        assert_eq!(run.hold_for_skill(SkillReview { source: "kept".into(), path: "/s".into(), fingerprint: "c".into() }), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn stalled_on_parks_with_the_given_question_and_resumes() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.pause();
        let q = "Codex isn't signed in on this Mac; sign in in its tab, then Retry";
        assert_eq!(run.stalled_on(q, login_park(), T), Step::Park);
        assert_eq!(
            run.state,
            RunState::NeedsYou {
                stage: "triage".into(),
                question: q.into()
            }
        );
        assert!(run.is_stalled());
        assert!(!run.paused);
        assert_eq!(run.parked_on, Some(login_park()));
        assert!(run.resume_stalled());
        assert_eq!(run.parked_on, None, "running again");
        // Not running: nothing to park.
        run.stalled(StallCause::NoResult, T);
        assert_eq!(run.parked_on, None, "a stall that is not the screen's");
        let before = run.clone();
        assert_eq!(run.stalled_on(q, login_park(), T), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn the_park_marker_clears_on_retry_stop_and_a_result() {
        let bp = Blueprint::builtin();
        let parked = || {
            let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
            run.stalled_on("q", login_park(), T);
            run
        };
        let mut run = parked();
        run.retry(&bp, None, T);
        assert_eq!(run.parked_on, None, "retry");
        let mut run = parked();
        run.stop(&bp, T);
        assert_eq!(run.parked_on, None, "stop");
        // A late result: the app resumes the stall, then applies it.
        let mut run = parked();
        run.resume_stalled();
        run.parked_on = Some(login_park());
        run.apply_result(&bp, triage("implement"), T);
        assert_eq!(run.parked_on, None, "a result");
        let mut run = parked();
        run.resume_stalled();
        run.parked_on = Some(login_park());
        run.apply_unreadable("bad json", T);
        assert_eq!(run.parked_on, None, "an unreadable result");
    }

    #[test]
    fn the_park_marker_is_saved_and_old_runs_load_without_it() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.stalled_on("q", login_park(), T);
        let json = serde_json::to_string(&run).unwrap();
        let back: Run = serde_json::from_str(&json).unwrap();
        assert_eq!(back.parked_on, Some(login_park()));
        let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
        old.as_object_mut().unwrap().remove("parked_on");
        let old: Run = serde_json::from_value(old).unwrap();
        assert_eq!(old.parked_on, None);
    }

    #[test]
    fn each_stall_cause_says_what_to_check() {
        let q = |cause: StallCause| cause.question("triage");
        assert_eq!(
            q(StallCause::NotStarted),
            "The triage agent has not started. Check its tab; it may be waiting on a folder-trust prompt."
        );
        assert_eq!(q(StallCause::Exited), "The triage agent exited.");
        assert_eq!(
            q(StallCause::Unreachable),
            "openOrchestra could not tell whether the triage agent is still running."
        );
        assert_eq!(
            q(StallCause::TabClosed),
            "The triage tab was closed before its agent wrote a result."
        );
        assert_eq!(
            q(StallCause::Interrupted),
            "The triage stage was cut short when openOrchestra quit."
        );
    }

    #[test]
    fn a_stalled_attempt_resumes_and_takes_its_late_result() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        // Not stalled while running: nothing to resume.
        assert!(!run.resume_stalled());
        run.stalled(StallCause::NotStarted, T);
        assert!(run.resume_stalled());
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "triage".into()
            }
        );
        assert!(!run.is_stalled());
        assert_eq!(run.attempts.len(), 1, "the same attempt, not a new one");
        let step = run.apply_result(&bp, triage("implement"), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "implement".into(),
                attempt: 1
            }
        );
    }

    #[test]
    fn an_ask_or_a_failure_is_never_resumed() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(
            &bp,
            StageResult::Ask {
                question: "Which?".into(),
            },
            T,
        );
        assert!(!run.is_stalled());
        let before = run.clone();
        assert!(!run.resume_stalled());
        assert_eq!(run, before);

        let (mut run, _) = Run::start("r2", "t1", "x", &bp, BTreeMap::new(), T);
        run.foreman_failed("no", T);
        assert!(!run.resume_stalled());
        assert!(matches!(run.state, RunState::Failed { .. }));
    }

    #[test]
    fn foreman_failed_fails_the_run() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("handoff"), T);
        assert_eq!(run.current().unwrap().stage, "handoff");
        assert_eq!(run.foreman_failed("gh missing", T), Step::Fail);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "handoff".into(),
                reason: "gh missing".into()
            }
        );
    }

    #[test]
    fn retry_after_foreman_failed_keeps_the_implement_outputs() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("implement"), T);
        let r = done(
            "",
            &[
                ("summary", "s"),
                ("checks", "c"),
                ("pr_title", "Add CSV export"),
                ("pr_body", "b"),
            ],
        );
        run.apply_result(&bp, r, T);
        let step = run.apply_result(&bp, verify_done(""), T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "handoff".into()
            }
        );
        assert_eq!(run.foreman_failed("push rejected", T), Step::Fail);
        let step = run.retry(&bp, None, T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "handoff".into()
            }
        );
        assert!(run.current().unwrap().inputs["report"].contains("risk: low"));
        // The implement outputs the PR is made from are still the run's.
        assert!(run
            .attempts
            .iter()
            .any(|a| a.stage == "implement" && done_lines(a).unwrap().contains("Add CSV export")));
    }

    #[test]
    fn runaway_run_fails_after_attempt_cap() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        run.apply_result(&bp, spec_done(), T);
        let mut step = Step::Park;
        for _ in 0..MAX_ATTEMPTS {
            step = run.send_feedback(&bp, "again", T);
            if step == Step::Fail {
                break;
            }
            run.apply_result(&bp, spec_done(), T);
        }
        assert_eq!(step, Step::Fail);
        assert_eq!(run.attempts.len(), MAX_ATTEMPTS);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "spec".into(),
                reason: "stopped after 20 stage attempts".into()
            }
        );
    }

    #[test]
    fn run_round_trips_through_json() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        run.current_mut().unwrap().tab_id = Some(7);
        run.pending_note = Some("n".into());
        let text = serde_json::to_string(&run).unwrap();
        let back: Run = serde_json::from_str(&text).unwrap();
        assert_eq!(back, run);
    }

    const T2: &str = "2026-11-26T10:05:00Z";

    fn asking() -> (Blueprint, Run) {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(
            &bp,
            StageResult::Ask {
                question: "Which menu?".into(),
            },
            T,
        );
        (bp, run)
    }

    #[test]
    fn a_run_mark_overrides_the_blueprint_approval() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start(
            "r1",
            "t1",
            "x",
            &bp,
            BTreeMap::from([("spec".into(), false)]),
            T,
        );
        run.apply_result(&bp, triage("spec"), T);
        let step = run.apply_result(&bp, spec_done(), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "implement".into(),
                attempt: 1
            }
        );
    }

    #[test]
    fn an_unlisted_stage_uses_the_blueprint_mark() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        assert_eq!(run.apply_result(&bp, spec_done(), T), Step::Park);
        assert!(matches!(run.state, RunState::AwaitingApproval { .. }));
    }

    #[test]
    fn answer_resumes_the_same_attempt_and_records_the_exchange() {
        let (bp, mut run) = asking();
        assert!(run.is_asking());
        let step = run.answer("Use View", T2);
        assert_eq!(
            step,
            Step::Answer {
                text: "Use View".into()
            }
        );
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "triage".into()
            }
        );
        assert_eq!(run.attempts.len(), 1);
        let a = run.current().unwrap();
        assert_eq!(a.result, None);
        assert_eq!(a.finished_at, None);
        assert_eq!(
            a.exchanges,
            vec![Exchange {
                question: "Which menu?".into(),
                answer: "Use View".into(),
                asked_at: T.into(),
                answered_at: T2.into()
            }]
        );
        let step = run.apply_result(&bp, triage("implement"), T2);
        assert!(matches!(step, Step::Start { .. }));
    }

    #[test]
    fn answer_is_refused_for_a_stall_and_for_a_running_stage() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        assert_eq!(run.answer("hi", T2), Step::Park);
        run.stalled(StallCause::Exited, T);
        assert!(!run.is_asking());
        let before = run.clone();
        assert_eq!(run.answer("hi", T2), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn answer_fresh_starts_a_new_attempt_with_the_exchange_as_its_note() {
        let (bp, mut run) = asking();
        let step = run.answer_fresh(&bp, "Use View", T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        assert_eq!(
            run.current().unwrap().inputs["note"],
            "You asked: Which menu?\nThe answer: Use View"
        );

        let (bp, mut run) = asking();
        run.answer("Use View", T2);
        let step = run.answer_fresh(&bp, "Use View", T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        assert_eq!(
            run.current().unwrap().inputs["note"],
            "You asked: Which menu?\nThe answer: Use View"
        );
        assert_eq!(run.attempts[0].finished_at.as_deref(), Some(T2));
        assert_eq!(run.attempts[0].result, None);
    }

    #[test]
    fn retry_after_an_in_place_answer_carries_the_answer_as_its_note() {
        let (bp, mut run) = asking();
        run.answer("Use View", T2);
        // The resumed agent stalls before it acts on the answer.
        run.stalled(StallCause::Exited, T2);
        let step = run.retry(&bp, None, T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        assert_eq!(
            run.current().unwrap().inputs["note"],
            "You asked: Which menu?\nThe answer: Use View"
        );
        // A note given wins over the exchange.
        let (bp, mut run) = asking();
        run.answer("Use View", T2);
        run.stalled(StallCause::Exited, T2);
        run.retry(&bp, Some("Mine"), T2);
        assert_eq!(run.current().unwrap().inputs["note"], "Mine");
        // Nothing answered in place: no note.
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.stalled(StallCause::Exited, T);
        run.retry(&bp, None, T2);
        assert!(!run.current().unwrap().inputs.contains_key("note"));
    }

    #[test]
    fn answer_fresh_is_refused_when_nothing_was_asked() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        assert_eq!(run.answer_fresh(&bp, "x", T2), Step::Park);
        assert_eq!(run.attempts.len(), 1);
    }

    #[test]
    fn m1_run_json_without_new_fields_loads() {
        let bp = Blueprint::builtin();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let mut v = serde_json::to_value(&run).unwrap();
        v.as_object_mut().unwrap().remove("approvals");
        v["attempts"][0]
            .as_object_mut()
            .unwrap()
            .remove("exchanges");
        let run: Run = serde_json::from_value(v).unwrap();
        assert!(run.approvals.is_empty() && run.attempts[0].exchanges.is_empty());
        assert!(!run.snapshot_late);
    }

    fn waiting_spec() -> (Blueprint, Run) {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add export", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        run.apply_result(&bp, spec_done(), T);
        (bp, run)
    }

    fn answer(q: &str, a: &str, recommended: bool) -> ReviewAnswer {
        ReviewAnswer {
            question: q.into(),
            answer: a.into(),
            recommended,
        }
    }

    #[test]
    fn spec_declares_open_questions() {
        let bp = Blueprint::builtin();
        let outputs = &bp.stage("spec").unwrap().outputs;
        let f = outputs.iter().find(|f| f.name == "open_questions").unwrap();
        assert_eq!(
            f.description,
            r#"a JSON list of the decisions you could not make yourself, each {"question", "options" (optional), "recommended", "why"}; [] when there are none."#
        );
        let prompt = &bp.stage("spec").unwrap().prompt;
        assert!(prompt.contains("`open_questions`"), "{prompt}");
        assert!(
            prompt.contains("\"Answers to your open questions:\""),
            "{prompt}"
        );
    }

    #[test]
    fn send_answers_reruns_the_stage_with_the_answers_as_feedback() {
        let (bp, mut run) = waiting_spec();
        let answers = vec![answer("Which menu?", "File", false)];
        let step = run.send_answers(&bp, answers.clone(), Some("also rename it"), T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "spec".into(),
                attempt: 2
            }
        );
        assert_eq!(run.attempts[1].review_answers, answers);
        let cur = run.current().unwrap();
        // The spec stage declares `feedback`, which send_feedback fills.
        assert_eq!(
            cur.inputs["feedback"],
            answers_feedback(&answers, Some("also rename it"))
        );
        assert!(!cur.inputs.contains_key("note"));
        assert!(cur.review_answers.is_empty());
        assert_eq!(run.pending_note, None);
    }

    #[test]
    fn stages_after_an_approval_see_the_chosen_answers_not_open_questions() {
        // Found in the M2 live check: implement got spec's raw
        // `open_questions` and asked them again, though the owner had
        // approved the recommendations.
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add export", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        let questions = r#"[{"question": "Which menu?", "options": ["File", "View"], "recommended": "View", "why": "w"}]"#;
        run.apply_result(
            &bp,
            done(
                "implement",
                &[
                    ("spec_path", "docs/spec.md"),
                    ("decisions", "d"),
                    ("open_questions", questions),
                ],
            ),
            T,
        );
        run.approve_with(&bp, vec![answer("Which menu?", "View", true)], T2);
        let spec = &run.current().unwrap().inputs["spec"];
        assert!(!spec.contains("open_questions"), "{spec}");
        assert!(spec.contains("answered_questions"), "{spec}");
        assert!(spec.contains("Which menu?"), "{spec}");
        assert!(spec.contains("\"answer\": \"View\""), "{spec}");
        assert!(spec.contains("spec_path: docs/spec.md"), "{spec}");
    }

    #[test]
    fn send_answers_is_refused_unless_awaiting_approval() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let before = run.clone();
        let step = run.send_answers(&bp, vec![answer("q", "a", false)], None, T2);
        assert_eq!(step, Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn approve_with_records_recommended_answers_and_refuses_a_changed_one() {
        let (bp, mut run) = waiting_spec();
        let before = run.clone();
        let changed = vec![
            answer("Which menu?", "View", true),
            answer("Icon?", "Star", false),
        ];
        assert_eq!(run.approve_with(&bp, changed, T2), Step::Park);
        assert_eq!(run, before);

        let answers = vec![answer("Which menu?", "View", true)];
        let step = run.approve_with(&bp, answers.clone(), T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "implement".into(),
                attempt: 1
            }
        );
        assert_eq!(run.attempts[1].review_answers, answers);

        // Not awaiting approval any more: nothing is recorded.
        let before = run.clone();
        assert_eq!(run.approve_with(&bp, answers, T2), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn m1_attempts_load_without_review_answers() {
        let (_, mut run) = waiting_spec();
        run.attempts[1].review_answers = vec![answer("q", "a", true)];
        let text = serde_json::to_string(&run).unwrap();
        assert_eq!(serde_json::from_str::<Run>(&text).unwrap(), run);
        let mut v = serde_json::to_value(&run).unwrap();
        for a in v["attempts"].as_array_mut().unwrap() {
            a.as_object_mut().unwrap().remove("review_answers");
        }
        let back: Run = serde_json::from_value(v).unwrap();
        assert!(back.attempts.iter().all(|a| a.review_answers.is_empty()));
    }

    fn running() -> (Blueprint, Run) {
        let bp = Blueprint::builtin();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        (bp, run)
    }

    #[test]
    fn stop_fails_a_running_run_and_its_attempt() {
        let (_, mut run) = running();
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Fail);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "triage".into(),
                reason: "stopped by you".into()
            }
        );
        let cur = run.current().unwrap();
        assert_eq!(
            cur.result,
            Some(StageResult::Fail {
                reason: "stopped by you".into()
            })
        );
        assert_eq!(cur.finished_at.as_deref(), Some("200"));
        assert!(run.is_stopped());
        assert!(!run.is_active());
    }

    #[test]
    fn stop_works_while_awaiting_approval_and_needs_you() {
        let (_, mut run) = waiting_spec();
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Fail);
        assert!(run.is_stopped());
        // The attempt's Done result and finish time are kept.
        let cur = run.current().unwrap();
        assert!(matches!(cur.result, Some(StageResult::Done { .. })));
        assert_eq!(cur.finished_at.as_deref(), Some(T));

        let (_, mut run) = asking();
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Fail);
        assert!(run.is_stopped());
        assert!(matches!(
            run.current().unwrap().result,
            Some(StageResult::Ask { .. })
        ));

        let (_, mut run) = running();
        run.stalled(StallCause::Exited, T);
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Fail);
        assert!(run.is_stopped());
        assert_eq!(
            run.current().unwrap().result,
            Some(StageResult::Fail {
                reason: "stopped by you".into()
            })
        );
    }

    #[test]
    fn stop_on_a_completed_or_failed_run_parks() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.foreman_failed("no", T);
        let before = run.clone();
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Park);
        assert_eq!(run, before);
        assert!(!run.is_stopped());

        let mut run = before;
        run.state = RunState::Completed;
        let before = run.clone();
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn foreman_done_after_stop_parks() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("handoff"), T);
        assert_eq!(run.current().unwrap().stage, "handoff");
        assert_eq!(run.stop(&Blueprint::builtin(), "200"), Step::Fail);
        let step = run.foreman_done(&bp, None, BTreeMap::new(), T2);
        assert_eq!(step, Step::Park);
        assert!(run.is_stopped());
        assert_eq!(run.attempts.len(), 2);
    }

    #[test]
    fn retry_after_stop_starts_a_new_attempt() {
        let (bp, mut run) = running();
        run.stop(&Blueprint::builtin(), "200");
        let step = run.retry(&bp, None, T2);
        assert_eq!(
            step,
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        assert!(!run.is_stopped());
    }

    #[test]
    fn pause_only_while_running() {
        let (_, mut run) = running();
        assert!(run.pause());
        assert!(run.paused);
        assert!(!run.pause(), "already paused");
        let (_, mut parked) = asking();
        let before = parked.clone();
        assert!(!parked.pause());
        assert_eq!(parked, before);
        run.resume();
        run.stop(&Blueprint::builtin(), "200");
        assert!(!run.pause());
    }

    #[test]
    fn resume_only_while_paused() {
        let (_, mut run) = running();
        assert!(!run.resume(), "not paused");
        run.pause();
        assert!(run.resume());
        assert!(!run.paused);
        // Paused, but no longer running: refused.
        run.pause();
        run.stalled(StallCause::Exited, T);
        assert!(!run.resume());
    }

    #[test]
    fn a_result_while_paused_clears_it() {
        let (bp, mut run) = running();
        run.pause();
        run.apply_result(&bp, triage("implement"), T2);
        assert!(!run.paused);
        run.pause();
        run.apply_result(
            &bp,
            StageResult::Ask {
                question: "q".into(),
            },
            T2,
        );
        assert!(!run.paused);
    }

    #[test]
    fn retry_clears_paused() {
        let (bp, mut run) = running();
        run.stalled(StallCause::Exited, T);
        // A stall clears it too; set by hand to see retry clear it.
        run.paused = true;
        run.retry(&bp, None, T2);
        assert!(!run.paused);
    }

    #[test]
    fn stalled_clears_paused() {
        let (_, mut run) = running();
        run.pause();
        assert_eq!(run.stalled(StallCause::TabClosed, T), Step::Park);
        assert!(run.is_stalled());
        assert!(!run.paused);
    }

    #[test]
    fn an_unreadable_result_clears_paused() {
        let (_, mut run) = running();
        run.pause();
        assert!(matches!(
            run.apply_unreadable("not JSON", T2),
            Step::Correct { .. }
        ));
        assert!(!run.paused, "the corrected agent is watched again");
    }

    #[test]
    fn stop_clears_paused() {
        let (_, mut run) = running();
        run.pause();
        run.stop(&Blueprint::builtin(), "200");
        assert!(!run.paused);
    }

    #[test]
    fn mark_done_running_closes_attempt() {
        let (bp, mut run) = running();
        run.pause();
        run.parked_on = Some(login_park());
        run.limit_streak = 2;
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        assert_eq!(run.state, RunState::Completed);
        let cur = run.current().unwrap();
        assert_eq!(
            cur.result,
            Some(StageResult::Fail {
                reason: ENDED_REASON.into()
            })
        );
        assert!(run.ended_by_you(0));
        assert_eq!(cur.finished_at.as_deref(), Some("200"));
        // Not a failure, and done with: no slot, no Retry.
        assert!(!run.is_stopped());
        assert!(!run.is_active());
        assert!(!run.paused && run.parked_on.is_none() && run.limit_streak == 0);
        // The epoch stamp the app passes is kept as RFC 3339.
        assert_eq!(run.marked_done_at.as_deref(), Some("1970-01-01T00:03:20Z"));
        assert_eq!(run.held, None);
    }

    #[test]
    fn mark_done_keeps_a_finished_attempts_result() {
        // Waiting on approval: the Done result and its finish are kept.
        let (bp, mut run) = waiting_spec();
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        let cur = run.current().unwrap();
        assert!(matches!(cur.result, Some(StageResult::Done { .. })));
        assert_eq!(cur.finished_at.as_deref(), Some(T));
        assert_eq!(run.state, RunState::Completed);
        // Failed (stopped included): its Fail result stays.
        let (bp, mut run) = running();
        run.stop(&bp, "150");
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        assert!(matches!(
            run.current().unwrap().result,
            Some(StageResult::Fail { .. })
        ));
        assert!(!run.is_stopped());
        assert!(run.marked_done_at.is_some());
        assert!(!run.ended_by_you(0), "stopped before it was marked");
        // Asking, stalled, limited, queued and held runs are marked too.
        let (bp, mut run) = asking();
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        let (bp, mut run) = running();
        run.stalled(StallCause::Exited, T);
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        assert!(run.ended_by_you(0));
        let (bp, mut run) = running();
        run.limited("claude-code", T2, T);
        assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
        for state in [RunState::Queued { since: T.into() }, RunState::Held { on: 1 }] {
            let (bp, mut run) = running();
            run.state = state;
            assert_eq!(run.mark_done(&bp, "200"), Step::Finish);
            assert_eq!(run.state, RunState::Completed);
        }
    }

    #[test]
    fn mark_done_not_offered_when_done_or_split() {
        for state in [RunState::Completed, RunState::Split { items: 2 }] {
            let (bp, mut run) = running();
            run.state = state;
            let before = run.clone();
            assert_eq!(run.mark_done(&bp, "200"), Step::Park);
            assert_eq!(run, before);
        }
    }

    #[test]
    fn marked_done_round_trips() {
        let (bp, mut run) = running();
        // A run.json from before the field still loads.
        let mut v = serde_json::to_value(&run).unwrap();
        v.as_object_mut().unwrap().remove("marked_done_at");
        let old: Run = serde_json::from_value(v).unwrap();
        assert_eq!(old.marked_done_at, None);
        // A marked run reads back with its stamp and its ended attempt.
        run.mark_done(&bp, "1764670000");
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back, run);
        assert_eq!(back.marked_done_at.as_deref(), Some("2025-12-02T10:06:40Z"));
        assert!(back.ended_by_you(0));
    }

    #[test]
    fn a_marked_run_reads_with_the_result_shapes_older_builds_know() {
        // The result enum as builds before Mark as done have it: a marked
        // run's file must hold nothing else, or they would drop the run.
        #[allow(dead_code)]
        #[derive(Deserialize)]
        #[serde(tag = "status", rename_all = "lowercase")]
        enum OldResult {
            Done {
                #[serde(default)]
                next: Option<String>,
                #[serde(default)]
                outputs: BTreeMap<String, serde_json::Value>,
            },
            Ask {
                question: String,
            },
            Fail {
                reason: String,
            },
        }
        let (bp, mut run) = running();
        run.mark_done(&bp, "200");
        let v = serde_json::to_value(&run).unwrap();
        let result = v["attempts"][0]["result"].clone();
        assert_eq!(result["status"], "fail");
        assert!(serde_json::from_value::<OldResult>(result).is_ok());
        // An agent's own failure with the same words, in a run not marked
        // done, is a failure.
        let (bp, mut run) = running();
        run.apply_result(
            &bp,
            StageResult::Fail {
                reason: ENDED_REASON.into(),
            },
            T,
        );
        assert!(!run.ended_by_you(0));
    }

    #[test]
    fn the_mark_stamp_is_rfc3339_of_the_epoch_stamp() {
        for secs in [0i64, 200, 951_782_400, 1_764_670_000, 4_102_444_799] {
            let stamp = rfc3339_of_secs(secs);
            assert_eq!(rfc3339_secs(&stamp), Some(secs), "{stamp}");
        }
        assert_eq!(rfc3339_of_secs(951_782_400), "2000-02-29T00:00:00Z");
        // A stamp that is not epoch seconds is kept as it is.
        let (bp, mut run) = running();
        run.mark_done(&bp, T);
        assert_eq!(run.marked_done_at.as_deref(), Some(T));
    }

    #[test]
    fn mark_done_item_lets_chain_continue() {
        let (bp, _, mut items) = split_into(3);
        assert!(matches!(items[1].state, RunState::Held { on: 1 }));
        // Item 1 is stuck, asking; marked done, it counts as completed.
        items[0].start_queued(&bp, T);
        items[0].apply_result(&bp, StageResult::Ask { question: "?".into() }, T);
        assert!(chain_release(&items, "r1", 1).is_none());
        assert_eq!(items[0].mark_done(&bp, "200"), Step::Finish);
        assert_eq!(chain_advance(&mut items, "r1", 1, "201").as_deref(), Some("r1-2"));
        assert!(matches!(items[1].state, RunState::Queued { .. }));
        assert_eq!(items[2].state, RunState::Held { on: 2 });
    }

    #[test]
    fn nudge_counts_on_the_current_attempt() {
        let (_, mut run) = running();
        assert!(run.nudge());
        assert_eq!(run.current().unwrap().nudges, 1);
        run.stalled(StallCause::NoResult, T);
        assert!(run.nudge());
        assert_eq!(run.current().unwrap().nudges, 2);
        // Asking is not a stall.
        let (_, mut run) = asking();
        assert!(!run.nudge());
        assert_eq!(run.current().unwrap().nudges, 0);
    }

    #[test]
    fn nudge_while_paused_is_refused() {
        let (_, mut run) = running();
        run.pause();
        assert!(!run.nudge());
        assert_eq!(run.current().unwrap().nudges, 0);
    }

    #[test]
    fn a_run_without_paused_loads() {
        let (_, run) = running();
        let mut v = serde_json::to_value(&run).unwrap();
        v.as_object_mut().unwrap().remove("paused");
        let run: Run = serde_json::from_value(v).unwrap();
        assert!(!run.paused);
    }

    fn no_files(_: &str) -> std::io::Result<String> {
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "none"))
    }

    /// fix (agent, capped at 2) -> ci (watch_ci) -> green: ship, red: fix.
    fn loop_bp() -> Blueprint {
        let yaml = "blueprint:
  start:
    to: fix
  stages:
    fix:
      worker: builder
      max_rounds: 2
      prompt: hi
      to: ci
    ci:
      does: watch_ci
      to:
        - { stage: ship, when: green }
        - { stage: fix, when: red }
    ship:
      does: deliver
      to: end
";
        Blueprint::parse(yaml, &no_files).unwrap()
    }

    /// Finish the running fix attempt and park the run at ci.
    fn fix_to_ci(run: &mut Run, bp: &Blueprint) {
        assert_eq!(
            run.apply_result(bp, done("ci", &[]), T),
            Step::Foreman { stage: "ci".into() }
        );
    }

    fn cap_failed() -> (Blueprint, Run) {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        run.foreman_done(&bp, Some("red"), BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        let step = run.foreman_done(&bp, Some("red"), BTreeMap::new(), T);
        assert_eq!(step, Step::Fail);
        (bp, run)
    }

    #[test]
    fn foreman_routes_by_outcome() {
        let bp = loop_bp();
        let at_ci = || {
            let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
            fix_to_ci(&mut run, &bp);
            run
        };
        let mut run = at_ci();
        assert_eq!(
            run.foreman_done(&bp, Some("red"), BTreeMap::new(), T),
            Step::Start {
                stage: "fix".into(),
                attempt: 2
            }
        );
        let mut run = at_ci();
        assert_eq!(
            run.foreman_done(&bp, Some("green"), BTreeMap::new(), T),
            Step::Foreman {
                stage: "ship".into()
            }
        );
        let mut run = at_ci();
        assert_eq!(
            run.foreman_done(&bp, Some("blue"), BTreeMap::new(), T),
            Step::Fail
        );
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "ci".into(),
                reason: "ci has no route for outcome blue".into()
            }
        );
    }

    #[test]
    fn foreman_done_without_outcome_takes_the_first_route() {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        assert_eq!(
            run.foreman_done(&bp, None, BTreeMap::new(), T),
            Step::Foreman {
                stage: "ship".into()
            }
        );
    }

    #[test]
    fn a_gated_app_stage_waits_for_approval_after_its_job() {
        let mut bp = loop_bp();
        bp.stages.get_mut("ci").unwrap().approval = true;
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        assert_eq!(run.foreman_done(&bp, Some("green"), BTreeMap::new(), T), Step::Park);
        assert_eq!(run.state, RunState::AwaitingApproval { stage: "ci".into() });
        // Approved, it follows the route its job took.
        assert_eq!(run.approve(&bp, T), Step::Foreman { stage: "ship".into() });
    }

    #[test]
    fn a_fix_stage_stops_at_its_cap() {
        let (_, run) = cap_failed();
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "fix".into(),
                reason: "fix reached its limit of 2 rounds".into()
            }
        );
    }

    #[test]
    fn retry_after_the_cap_grants_exactly_one_round() {
        let (bp, mut run) = cap_failed();
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Start {
                stage: "fix".into(),
                attempt: 3
            }
        );
        assert_eq!(run.extra_rounds["fix"], 1);
        fix_to_ci(&mut run, &bp);
        assert_eq!(
            run.foreman_done(&bp, Some("red"), BTreeMap::new(), T),
            Step::Fail
        );
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "fix".into(),
                reason: "fix reached its limit of 3 rounds".into()
            }
        );
    }

    #[test]
    fn retry_after_a_stall_does_not_grant_a_round() {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.stalled(StallCause::NoResult, T);
        assert!(matches!(run.retry(&bp, None, T), Step::Start { .. }));
        assert!(run.extra_rounds.is_empty());
    }

    #[test]
    fn the_run_wide_cap_counts_from_the_last_retry() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("spec"), T);
        run.apply_result(&bp, spec_done(), T);
        while run.attempts.len() < MAX_ATTEMPTS - 1 {
            run.send_feedback(&bp, "again", T);
            run.apply_result(&bp, spec_done(), T);
        }
        assert!(matches!(
            run.send_feedback(&bp, "again", T),
            Step::Start { .. }
        ));
        assert_eq!(run.attempts.len(), MAX_ATTEMPTS);
        run.apply_result(&bp, spec_done(), T);
        assert_eq!(run.send_feedback(&bp, "again", T), Step::Fail);
        assert_eq!(run.attempts.len(), MAX_ATTEMPTS);
        assert!(matches!(run.retry(&bp, None, T), Step::Start { .. }));
        assert_eq!(run.attempts.len(), MAX_ATTEMPTS + 1);
    }

    #[test]
    fn old_runs_load_without_the_new_fields() {
        let bp = Blueprint::builtin();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let mut v = serde_json::to_value(&run).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("extra_rounds");
        o.remove("attempts_at_retry");
        for key in [
            "parent",
            "item",
            "inherited",
            "idea_request",
            "base",
            "cut_from",
        ] {
            o.remove(key);
        }
        let run: Run = serde_json::from_value(v).unwrap();
        assert!(run.base.is_none() && run.cut_from.is_none());
        assert!(run.extra_rounds.is_empty() && run.attempts_at_retry == 0);
        assert_eq!((run.parent, run.item), (None, None));
        assert!(run.inherited.is_empty() && run.idea_request.is_none());
        // The new states keep the serde shape of the old ones.
        for (state, json) in [
            (
                RunState::Split { items: 3 },
                serde_json::json!({"state": "split", "items": 3}),
            ),
            (
                RunState::Queued { since: T.into() },
                serde_json::json!({"state": "queued", "since": T}),
            ),
            (
                RunState::Held { on: 2 },
                serde_json::json!({"state": "held", "on": 2}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&state).unwrap(), json);
            assert_eq!(serde_json::from_value::<RunState>(json).unwrap(), state);
        }
    }

    #[test]
    fn last_outcome_reads_the_latest_done_attempt() {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        let out = BTreeMap::from([("outcome".to_string(), serde_json::json!("red"))]);
        run.foreman_done(&bp, Some("red"), out, T);
        assert_eq!(run.last_outcome("ci").as_deref(), Some("red"));
        assert_eq!(run.last_outcome("fix"), None);
    }

    #[test]
    fn retry_at_the_cap_after_a_stall_grants_one_round() {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        fix_to_ci(&mut run, &bp);
        run.foreman_done(&bp, Some("red"), BTreeMap::new(), T);
        run.stalled(StallCause::NoResult, T);
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Start {
                stage: "fix".into(),
                attempt: 3
            }
        );
        assert_eq!(run.extra_rounds["fix"], 1);
        fix_to_ci(&mut run, &bp);
        assert_eq!(
            run.foreman_done(&bp, Some("red"), BTreeMap::new(), T),
            Step::Fail
        );
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "fix".into(),
                reason: "fix reached its limit of 3 rounds".into()
            }
        );
    }

    /// spec -> plan (approval, splits into build) -> build (approval) -> end.
    fn split_bp() -> Blueprint {
        let yaml = "blueprint:
  start:
    to: spec
  stages:
    spec:
      worker: builder
      prompt: hi
      inputs: |-
        request: the ask
      outputs: |-
        spec_path: the spec
      to: plan
    plan:
      worker: planner
      prompt: hi
      approval: true
      inputs: |-
        request: the ask
        spec: the spec
      outputs: |-
        items: the pieces
      split: build
      to: build
    build:
      worker: builder
      prompt: hi
      approval: true
      inputs: |-
        request: the ask
        spec: the spec
        plan: the plan
      to: end
";
        Blueprint::parse(yaml, &no_files).unwrap()
    }

    fn plan_items(n: usize) -> String {
        let items: Vec<_> = (1..=n)
            .map(|k| serde_json::json!({"title": format!("Part {k}"), "goal": "g", "done_when": "d"}))
            .collect();
        serde_json::Value::Array(items).to_string()
    }

    /// An idea awaiting approval of a plan with `n` items.
    fn planned_with(id: &str, n: usize, approvals: BTreeMap<String, bool>) -> (Blueprint, Run) {
        let bp = split_bp();
        let (mut run, _) = Run::start(id, "t1", "Big idea", &bp, approvals, T);
        run.apply_result(&bp, done("", &[("spec_path", "docs/s.md")]), T);
        let step = run.apply_result(&bp, done("", &[("items", &plan_items(n))]), T);
        assert_eq!(step, Step::Park);
        (bp, run)
    }

    fn planned(n: usize) -> (Blueprint, Run) {
        planned_with("r1", n, BTreeMap::new())
    }

    fn ids(k: u32) -> String {
        format!("r1-{k}")
    }

    fn split_into(n: usize) -> (Blueprint, Run, Vec<Run>) {
        let (bp, mut idea) = planned(n);
        assert_eq!(idea.approve(&bp, T), Step::Split);
        let items = idea.split(&bp, "2026-11-26T11:00:00Z", &ids).unwrap();
        (bp, idea, items)
    }

    #[test]
    fn split_creates_items_in_order() {
        let (bp, mut idea) = planned(3);
        assert_eq!(idea.approve(&bp, T), Step::Split);
        // Approving a split stage does not route on; the app splits.
        assert_eq!(
            idea.state,
            RunState::AwaitingApproval {
                stage: "plan".into()
            }
        );
        let now = "2026-11-26T11:00:00Z";
        let items = idea.split(&bp, now, &ids).unwrap();
        assert_eq!(idea.state, RunState::Split { items: 3 });
        assert_eq!(items.len(), 3);
        let parsed = crate::review::parse_items(&serde_json::json!(plan_items(3))).unwrap();
        for (k, item) in items.iter().enumerate() {
            let k = k as u32 + 1;
            assert_eq!(item.id, format!("r1-{k}"));
            assert_eq!(item.parent.as_deref(), Some("r1"));
            assert_eq!(item.item, Some(k));
            assert_eq!(item.task_id, "t1");
            assert_eq!(item.blueprint, bp.name);
            assert_eq!(item.created_at, now);
            assert_eq!(
                item.request,
                crate::review::item_request(&parsed[k as usize - 1])
            );
            assert_eq!(item.idea_request.as_deref(), Some("Big idea"));
            assert!(item.attempts.is_empty());
        }
        assert_eq!(items[0].state, RunState::Queued { since: now.into() });
        assert_eq!(items[1].state, RunState::Held { on: 1 });
        assert_eq!(items[2].state, RunState::Held { on: 2 });
        // Splitting again is refused and changes nothing.
        let before = idea.clone();
        assert!(idea.split(&bp, now, &ids).is_err());
        assert_eq!(idea, before);
    }

    #[test]
    fn build_as_one_routes_the_idea_on_with_the_plan_and_no_items() {
        let (bp, mut idea) = planned(3);
        assert!(idea.awaits_split_approval(&bp));
        assert_eq!(idea.awaiting_plan_items(&bp).map(|i| i.len()), Some(3));
        assert_eq!(
            idea.approve_as_one(&bp, T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        assert_eq!(
            idea.state,
            RunState::Running {
                stage: "build".into()
            }
        );
        assert!(!idea.awaits_split_approval(&bp));
        assert_eq!(idea.parent, None);
        assert_eq!(idea.item, None);
        // The one build gets the whole plan as context, and no item.
        let build = idea.current().unwrap();
        assert!(build.inputs["plan"].contains("Part 1"), "{:?}", build.inputs);
        assert!(build.inputs["plan"].contains("Part 3"), "{:?}", build.inputs);
        assert!(!build.inputs.contains_key("item"));
        // It is never split after that.
        let before = idea.clone();
        assert!(idea.split(&bp, T, &ids).is_err());
        assert_eq!(idea, before);
    }

    #[test]
    fn build_as_one_parks_unless_an_idea_awaits_its_plan() {
        // Before the plan: a spec awaiting approval does not split.
        let bp = split_bp();
        let approvals = BTreeMap::from([("spec".to_string(), true)]);
        let (mut run, _) = Run::start("r1", "t1", "Big idea", &bp, approvals, T);
        run.apply_result(&bp, done("", &[("spec_path", "docs/s.md")]), T);
        assert_eq!(run.state, RunState::AwaitingApproval { stage: "spec".into() });
        let before = run.clone();
        assert_eq!(run.approve_as_one(&bp, T), Step::Park);
        assert_eq!(run, before);
        // A running idea.
        let (mut running, _) = Run::start("r1", "t1", "Big idea", &bp, BTreeMap::new(), T);
        let before = running.clone();
        assert_eq!(running.approve_as_one(&bp, T), Step::Park);
        assert_eq!(running, before);
        // An item, even one waiting on a split stage.
        let (_, mut item) = planned(2);
        item.parent = Some("idea".into());
        item.item = Some(1);
        let before = item.clone();
        assert!(!item.awaits_split_approval(&bp));
        assert_eq!(item.approve_as_one(&bp, T), Step::Park);
        assert_eq!(item, before);
        // A split idea.
        let (_, mut split, _) = split_into(2);
        let before = split.clone();
        assert_eq!(split.approve_as_one(&bp, T), Step::Park);
        assert_eq!(split, before);
    }

    #[test]
    fn approving_a_one_item_plan_builds_it_as_one_run() {
        let (bp, mut idea) = planned(1);
        assert_eq!(
            idea.approve(&bp, T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        assert_eq!(idea.parent, None);
        assert!(!idea.current().unwrap().inputs.contains_key("item"));
        // Several items still split.
        let (bp, mut idea) = planned(2);
        assert_eq!(idea.approve(&bp, T), Step::Split);
    }

    #[test]
    fn split_reason_is_the_plans_and_blank_means_none() {
        let bp = split_bp();
        let plan = |reason: Option<&str>| {
            let (mut run, _) = Run::start("r1", "t1", "Big idea", &bp, BTreeMap::new(), T);
            run.apply_result(&bp, done("", &[("spec_path", "docs/s.md")]), T);
            let items = plan_items(2);
            let mut outputs = vec![("items", items.as_str())];
            outputs.extend(reason.map(|r| ("split_reason", r)));
            run.apply_result(&bp, done("", &outputs), T);
            run
        };
        let run = plan(Some("  The launch lands first.  "));
        assert_eq!(run.split_reason(&bp).as_deref(), Some("The launch lands first."));
        assert_eq!(plan(Some("   ")).split_reason(&bp), None);
        assert_eq!(plan(None).split_reason(&bp), None);
        // It stays the idea's once split.
        let mut idea = run;
        idea.split(&bp, T, &ids).unwrap();
        assert_eq!(idea.split_reason(&bp).as_deref(), Some("The launch lands first."));
        // A run that never planned has none.
        let builtin = Blueprint::builtin();
        let (other, _) = Run::start("r2", "t1", "x", &builtin, BTreeMap::new(), T);
        assert_eq!(other.split_reason(&builtin), None);
    }

    /// An idea awaiting approval of a plan whose `items` output is `items`,
    /// past the check [`Run::apply_result`] makes (a run saved before it).
    fn planned_unchecked(items: &str) -> (Blueprint, Run) {
        let (bp, mut idea) = planned(1);
        if let Some(StageResult::Done { outputs, .. }) =
            idea.current_mut().and_then(|a| a.result.as_mut())
        {
            outputs.insert("items".into(), serde_json::json!(items));
        }
        (bp, idea)
    }

    #[test]
    fn a_plan_with_no_items_or_too_many_is_corrected_before_approval() {
        for (items, reason) in [
            (plan_items(0), "the plan has no items"),
            (
                plan_items(13),
                "the plan has more than 12 items; make it shorter",
            ),
            (
                "not a list".to_string(),
                "the plan's items could not be read",
            ),
        ] {
            let bp = split_bp();
            let (mut idea, _) = Run::start("r1", "t1", "Big idea", &bp, BTreeMap::new(), T);
            idea.apply_result(&bp, done("", &[("spec_path", "docs/s.md")]), T);
            // The planner is told what to fix before any approval card.
            assert_eq!(
                idea.apply_result(&bp, done("", &[("items", &items)]), T),
                Step::Correct {
                    message: format!(
                        "Your result was not accepted: {reason}. Write the result file again, corrected."
                    )
                }
            );
            assert_eq!(
                idea.state,
                RunState::Running {
                    stage: "plan".into()
                }
            );
            // A second bad plan fails the stage.
            idea.apply_result(&bp, done("", &[("items", &items)]), T);
            assert_eq!(
                idea.state,
                RunState::Failed {
                    stage: "plan".into(),
                    reason: format!(
                        "the agent's result was still invalid after a correction: {reason}"
                    )
                }
            );
        }
        // 1 and 12 items reach the approval card.
        for n in [1, 12] {
            let (_, idea) = planned(n);
            assert_eq!(
                idea.state,
                RunState::AwaitingApproval {
                    stage: "plan".into()
                }
            );
        }
    }

    #[test]
    fn zero_and_too_many_items_fail() {
        for (n, reason) in [
            (0, "the plan has no items"),
            (13, "the plan has more than 12 items; make it shorter"),
        ] {
            let (bp, mut idea) = planned_unchecked(&plan_items(n));
            assert_eq!(idea.approve(&bp, T), Step::Split);
            assert_eq!(idea.split(&bp, T, &ids), Err(reason.to_string()));
            assert_eq!(
                idea.state,
                RunState::Failed {
                    stage: "plan".into(),
                    reason: reason.into()
                }
            );
            // Retry runs the plan again.
            assert_eq!(
                idea.retry(&bp, None, T),
                Step::Start {
                    stage: "plan".into(),
                    attempt: 2
                }
            );
        }
        let (bp, mut idea) = planned(12);
        idea.approve(&bp, T);
        assert_eq!(idea.split(&bp, T, &ids).unwrap().len(), 12);
        // Unreadable items fail the stage too.
        let (bp, mut idea) = planned_unchecked("not a list");
        idea.approve(&bp, T);
        assert!(idea.split(&bp, T, &ids).is_err());
        assert!(matches!(idea.state, RunState::Failed { .. }));
    }

    #[test]
    fn items_read_the_ideas_outputs() {
        let (bp, _, mut items) = split_into(2);
        assert!(items[0].inherited["spec"].contains("spec_path: docs/s.md"));
        assert!(items[0].inherited["plan"].contains("items:"));
        assert_eq!(
            items[0].start_queued(&bp, T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        let inputs = &items[0].current().unwrap().inputs;
        assert!(inputs["spec"].contains("spec_path: docs/s.md"));
        assert!(inputs["plan"].contains("Part 2"));
        assert_eq!(inputs["request"], items[0].request);
        assert_eq!(inputs["item"], items[0].request);
        assert_eq!(inputs["idea"], "Big idea");
        assert!(items[0].request.starts_with("Part 1"));
        // Only a queued run starts.
        let before = items[1].clone();
        assert_eq!(items[1].start_queued(&bp, T), Step::Park);
        assert_eq!(items[1], before);
        // A run that is not an item gets neither input.
        let (plain, _) = Run::start("p", "t1", "x", &bp, BTreeMap::new(), T);
        let inputs = &plain.current().unwrap().inputs;
        assert!(!inputs.contains_key("item") && !inputs.contains_key("idea"));
    }

    #[test]
    fn an_items_base_is_one_of_its_inputs() {
        let (bp, _, mut items) = split_into(2);
        items[0].base = Some("feat/x-1".into());
        items[0].start_queued(&bp, T);
        assert_eq!(items[0].current().unwrap().inputs["base"], "feat/x-1");
        // No base, no input: the review diffs against the default branch.
        items[1].state = RunState::Queued { since: T.into() };
        items[1].start_queued(&bp, T);
        assert!(!items[1].current().unwrap().inputs.contains_key("base"));
    }

    #[test]
    fn item_branches_are_numbered_after_the_task_branch() {
        assert_eq!(item_branch("feat/big-idea", 1), "feat/big-idea-1");
        assert_eq!(item_branch("feat/big-idea", 12), "feat/big-idea-12");
    }

    /// Ideas "r1" (`na` items) and "b" (`nb` items), split, with all
    /// their items in one slice: r1's first.
    fn two_ideas(na: usize, nb: usize) -> (Blueprint, Run, Run, Vec<Run>) {
        let (bp, a, items_a) = split_into(na);
        let (_, mut b) = planned_with("b", nb, BTreeMap::new());
        b.approve(&bp, T);
        let items_b = b.split(&bp, T, &|k| format!("b-{k}")).unwrap();
        (bp, a, b, items_a.into_iter().chain(items_b).collect())
    }

    fn complete(bp: &Blueprint, run: &mut Run) {
        run.state = RunState::Queued { since: T.into() };
        run.start_queued(bp, T);
        assert_eq!(run.apply_result(bp, done("", &[]), T), Step::Finish);
    }

    fn fail_item(bp: &Blueprint, run: &mut Run) {
        run.state = RunState::Queued { since: T.into() };
        run.start_queued(bp, T);
        let reason = "no".to_string();
        assert_eq!(
            run.apply_result(bp, StageResult::Fail { reason }, T),
            Step::Fail
        );
    }

    #[test]
    fn only_the_app_marks_a_run_stopped_for_its_git_config() {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, Default::default(), T);
        // A stage that fails quoting any text is not that.
        run.apply_result(&bp, StageResult::Fail { reason: "The worktree's git config changed. Check it, then Retry.".into() }, T);
        assert!(matches!(run.state, RunState::Failed { .. }));
        assert!(!run.stopped_for_git_config());
        // The app's own check is.
        run.git_config_refused();
        assert!(run.stopped_for_git_config());
        // Survives a save.
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert!(back.stopped_for_git_config());
        // Its Retry starts a new attempt: a later stop is judged on its own.
        assert_ne!(run.retry(&bp, None, T), Step::Park);
        assert!(!run.stopped_for_git_config());
        run.foreman_failed("no", T);
        assert!(!run.stopped_for_git_config());
        // A run saved before the marker was kept has none.
        let mut old = serde_json::to_value(&run).unwrap();
        old.as_object_mut().unwrap().remove("git_config_refused_at");
        let old: Run = serde_json::from_value(old).unwrap();
        assert_eq!(old.git_config_refused_at, None);
    }

    #[test]
    fn items_keep_their_idea_s_git_config_record() {
        let (bp, mut idea) = planned(2);
        idea.git_config = Some("sha256:abc".into());
        assert_eq!(idea.approve(&bp, T), Step::Split);
        let items = idea.split(&bp, T, &ids).unwrap();
        // The worktree is shared: an item compares with what the idea saw
        // at its first launch, not with what it finds at its own.
        assert!(items.iter().all(|i| i.git_config.as_deref() == Some("sha256:abc")));
        let (bp, mut idea) = planned(2);
        idea.approve(&bp, T);
        assert!(idea.split(&bp, T, &ids).unwrap().iter().all(|i| i.git_config.is_none()));
    }

    #[test]
    fn items_start_with_no_approvals() {
        let marks = BTreeMap::from([("build".to_string(), true), ("plan".to_string(), false)]);
        let (bp, mut idea) = planned_with("r1", 2, marks);
        // A split stage waits for approval whatever the idea's mark says.
        assert!(matches!(idea.state, RunState::AwaitingApproval { .. }));
        idea.approve(&bp, T);
        let mut items = idea.split(&bp, T, &ids).unwrap();
        let build = bp.stage("build").unwrap();
        assert!(build.approval);
        for item in &items {
            assert!(bp
                .stages
                .keys()
                .all(|s| item.approvals.get(s) == Some(&false)));
            assert!(!item.needs_approval(build));
        }
        items[0].start_queued(&bp, T);
        assert_eq!(items[0].apply_result(&bp, done("", &[]), T), Step::Finish);
        // An item that reaches a split stage does not wait on it, and so
        // never splits again.
        let plan = bp.stage("plan").unwrap();
        assert!(!items[1].needs_approval(plan));
        items[1].begin(&bp, "plan", T);
        assert_eq!(
            items[1].apply_result(&bp, done("", &[("items", &plan_items(2))]), T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
    }

    #[test]
    fn a_failed_item_holds_the_rest_of_its_chain_only() {
        let (bp, _, _, mut all) = two_ideas(4, 4);
        // r1 is at item 2, which fails; b's item 1 is running.
        all[4].start_queued(&bp, T);
        complete(&bp, &mut all[0]);
        fail_item(&bp, &mut all[1]);
        let b_before = all[4..].to_vec();
        chain_hold(&mut all, "r1", 2);
        assert_eq!(all[0].state, RunState::Completed);
        assert!(matches!(all[1].state, RunState::Failed { .. }));
        assert_eq!(all[2].state, RunState::Held { on: 2 });
        assert_eq!(all[3].state, RunState::Held { on: 2 });
        assert_eq!(all[4..], b_before[..]);
        assert_eq!(all[7].state, RunState::Held { on: 3 });
        // Waiting on the owner holds the chain the same way.
        let (bp, _, mut a) = split_into(3);
        a[0].start_queued(&bp, T);
        a[0].stalled(StallCause::NoResult, T);
        chain_hold(&mut a, "r1", 1);
        assert!(matches!(a[0].state, RunState::NeedsYou { .. }));
        assert_eq!(a[1].state, RunState::Held { on: 1 });
        assert_eq!(a[2].state, RunState::Held { on: 1 });
    }

    #[test]
    fn release_queues_the_next_item() {
        let (bp, _, mut a) = split_into(3);
        // Nothing is released before an item completes.
        assert_eq!(chain_release(&a, "r1", 1), None);
        complete(&bp, &mut a[0]);
        assert_eq!(chain_release(&a, "r1", 1).as_deref(), Some("r1-2"));
        fail_item(&bp, &mut a[1]);
        chain_hold(&mut a, "r1", 2);
        assert_eq!(chain_release(&a, "r1", 2), None);
        // Retry item 2; once it completes, item 3 (held on 2) is next.
        assert!(matches!(a[1].retry(&bp, None, T), Step::Start { .. }));
        a[1].apply_result(&bp, done("", &[]), T);
        assert_eq!(chain_release(&a, "r1", 2).as_deref(), Some("r1-3"));
        complete(&bp, &mut a[2]);
        // The last item releases nothing.
        assert_eq!(chain_release(&a, "r1", 3), None);
    }

    #[test]
    fn advance_queues_the_next_item_and_repoints_the_held_ones() {
        let (bp, _, _, mut all) = two_ideas(4, 2);
        // Item 1 failed: the items after it wait on it.
        fail_item(&bp, &mut all[0]);
        chain_hold(&mut all, "r1", 1);
        assert_eq!(all[2].state, RunState::Held { on: 1 });
        // Nothing moves before it completes.
        assert_eq!(chain_advance(&mut all, "r1", 1, T), None);
        assert_eq!(all[1].state, RunState::Held { on: 1 });
        // Retried, it completes: item 2 is queued, items 3 and 4 now wait
        // each on the one before it, as after a split, and the other
        // idea's held item is left alone.
        assert!(matches!(all[0].retry(&bp, None, T), Step::Start { .. }));
        all[0].apply_result(&bp, done("", &[]), T);
        let now = "2026-11-26T12:00:00Z";
        assert_eq!(
            chain_advance(&mut all, "r1", 1, now).as_deref(),
            Some("r1-2")
        );
        assert_eq!(all[1].state, RunState::Queued { since: now.into() });
        assert_eq!(all[2].state, RunState::Held { on: 2 });
        assert_eq!(all[3].state, RunState::Held { on: 3 });
        assert_eq!(all[5].state, RunState::Held { on: 1 });
        // Released once: a second call changes nothing.
        assert_eq!(chain_advance(&mut all, "r1", 1, T), None);
        assert_eq!(all[1].state, RunState::Queued { since: now.into() });
    }

    #[test]
    fn release_picks_the_finished_items_idea() {
        let (bp, _, _, mut all) = two_ideas(2, 2);
        // r1's item 1 completed and its item 2 was already released; b's
        // item 1 completed with its item 2 still held.
        complete(&bp, &mut all[0]);
        all[1].state = RunState::Queued { since: T.into() };
        complete(&bp, &mut all[2]);
        assert_eq!(chain_release(&all, "r1", 1), None);
        assert_eq!(chain_release(&all, "b", 1).as_deref(), Some("b-2"));
        assert_eq!(chain_release(&all, "nope", 1), None);
    }

    #[test]
    fn new_states_are_active_but_only_running_counts_toward_the_cap() {
        let (bp, idea, items) = split_into(2);
        for run in [&idea, &items[0], &items[1]] {
            assert!(run.is_active(), "{:?}", run.state);
            assert!(!run.counts_toward_cap(&bp), "{:?}", run.state);
        }
        let (mut run, _) = Run::start("p", "t1", "x", &bp, BTreeMap::new(), T);
        assert!(run.is_active() && run.counts_toward_cap(&bp));
        run.apply_result(&bp, done("", &[("spec_path", "s")]), T);
        run.apply_result(&bp, done("", &[("items", &plan_items(1))]), T);
        assert!(run.is_active() && !run.counts_toward_cap(&bp));
        run.stalled(StallCause::NoResult, T);
        run.stop(&bp, T);
        assert!(!run.is_active() && !run.counts_toward_cap(&bp));
    }

    #[test]
    fn a_run_waiting_on_ci_takes_no_slot() {
        let bp = Blueprint::builtins()
            .into_iter()
            .find(|b| b.stage("monitor_ci").is_some())
            .unwrap();
        assert_eq!(
            bp.stage("monitor_ci").unwrap().does,
            Some(crate::blueprint::ForemanJob::WatchCi)
        );
        let (mut run, _) = Run::start("p", "t1", "x", &bp, BTreeMap::new(), T);
        for (stage, counts) in [
            // Waiting on CI, up to two hours: no slot.
            ("monitor_ci", false),
            // Its red route: an agent fixes CI, and takes a slot again.
            ("ci_fixes", true),
            // Every other app job still takes one.
            ("sync_base", true),
            ("create_pr", true),
            ("implement", true),
        ] {
            run.state = RunState::Running {
                stage: stage.into(),
            };
            assert_eq!(run.counts_toward_cap(&bp), counts, "{stage}");
        }
        // A stage the workflow does not know still counts.
        run.state = RunState::Running {
            stage: "gone".into(),
        };
        assert!(run.counts_toward_cap(&bp));
    }

    #[test]
    fn stopping_an_idea_stops_its_items_and_retry_resumes() {
        let (bp, mut idea, _, mut all) = two_ideas(3, 2);
        all[3].start_queued(&bp, T);
        complete(&bp, &mut all[0]);
        all[1].state = RunState::Queued { since: T.into() };
        all[1].start_queued(&bp, T);
        let b_before = all[3..].to_vec();
        assert!(idea.stop_idea(&mut all, &bp, T));
        assert_eq!(
            idea.state,
            RunState::Failed {
                stage: "plan".into(),
                reason: STOPPED_REASON.into()
            }
        );
        assert!(!idea.is_active());
        assert_eq!(all[0].state, RunState::Completed);
        assert!(all[1].is_stopped() && all[2].is_stopped());
        assert_eq!(
            all[1].current().unwrap().result,
            Some(StageResult::Fail {
                reason: STOPPED_REASON.into()
            })
        );
        assert_eq!(
            all[2].state,
            RunState::Failed {
                stage: "build".into(),
                reason: STOPPED_REASON.into()
            }
        );
        assert!(all[2].attempts.is_empty());
        assert_eq!(all[3..], b_before[..]);
        // Stopping it again changes nothing.
        let before = (idea.clone(), all.clone());
        assert!(!idea.stop_idea(&mut all, &bp, T));
        assert_eq!((idea.clone(), all.clone()), before);
        // Retry on the idea resumes at the stopped item, never re-plans,
        // and holds the ones after it again.
        assert_eq!(
            idea.retry_idea(&mut all, &bp, None, T),
            Step::Start {
                stage: "build".into(),
                attempt: 2
            }
        );
        assert_eq!(idea.state, RunState::Split { items: 3 });
        assert_eq!(idea.attempts.len(), 2);
        assert_eq!(all[2].state, RunState::Held { on: 2 });
        assert_eq!(all[3..], b_before[..]);
        // Retry on an idea that is not stopped does nothing.
        assert_eq!(idea.retry_idea(&mut all, &bp, None, T), Step::Park);
    }

    #[test]
    fn retry_item_resumes_its_own_idea_in_order() {
        let (bp, mut a, mut b, mut all) = two_ideas(3, 2);
        assert!(a.stop_idea(&mut all, &bp, T));
        assert!(b.stop_idea(&mut all, &bp, T));
        assert!(all.iter().all(Run::is_stopped));
        // Not past a stopped item.
        let before = all.clone();
        assert_eq!(Run::retry_item(&mut all, "r1", 2, &bp, None, T), Step::Park);
        assert_eq!(all, before);
        // Stopped before it started: Retry starts it at the split target,
        // and only that idea's items are held again.
        assert_eq!(
            Run::retry_item(&mut all, "b", 1, &bp, Some("go"), T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        assert_eq!(all[3].current().unwrap().inputs["note"], "go");
        assert_eq!(all[4].state, RunState::Held { on: 1 });
        assert_eq!(all[..3], before[..3]);
        assert_eq!(
            Run::retry_item(&mut all, "r1", 1, &bp, None, T),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        assert_eq!(all[1].state, RunState::Held { on: 1 });
        assert_eq!(all[2].state, RunState::Held { on: 2 });
        // An item that is not stopped or failed, or not there, is not
        // retried.
        assert_eq!(Run::retry_item(&mut all, "r1", 2, &bp, None, T), Step::Park);
        assert_eq!(Run::retry_item(&mut all, "r1", 9, &bp, None, T), Step::Park);
        assert_eq!(
            Run::retry_item(&mut all, "nope", 1, &bp, None, T),
            Step::Park
        );
    }

    #[test]
    fn dequeue_starts_the_attempt_a_run_was_queued_on() {
        // An agent stage begun, then queued by the app because the cap was
        // full: it starts that same attempt.
        let (bp, mut run) = running();
        run.state = RunState::Queued { since: T.into() };
        let inputs = run.current().unwrap().inputs.clone();
        assert_eq!(
            run.dequeue(&bp, T2),
            Step::Start {
                stage: "triage".into(),
                attempt: 1
            }
        );
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "triage".into()
            }
        );
        assert_eq!(run.attempts.len(), 1);
        let cur = run.current().unwrap();
        assert_eq!(cur.inputs, inputs);
        assert_eq!(cur.started_at, T2, "it starts when it leaves the queue");
        // A foreman stage begun, then queued.
        let (bp, mut run) = running();
        assert_eq!(
            run.apply_result(&bp, triage("handoff"), T),
            Step::Foreman {
                stage: "handoff".into()
            }
        );
        run.state = RunState::Queued { since: T.into() };
        assert_eq!(
            run.dequeue(&bp, T2),
            Step::Foreman {
                stage: "handoff".into()
            }
        );
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "handoff".into()
            }
        );
        assert_eq!(run.attempts.len(), 2);
        // Only a queued run leaves the queue.
        let before = run.clone();
        assert_eq!(run.dequeue(&bp, T2), Step::Park);
        assert_eq!(run, before);
    }

    #[test]
    fn dequeue_starts_a_run_with_no_begun_attempt_at_its_first_stage() {
        let (bp, _, mut items) = split_into(2);
        assert!(items[0].attempts.is_empty());
        assert_eq!(
            items[0].dequeue(&bp, T2),
            Step::Start {
                stage: "build".into(),
                attempt: 1
            }
        );
        assert_eq!(items[0].attempts.len(), 1);
        assert_eq!(
            items[0].state,
            RunState::Running {
                stage: "build".into()
            }
        );
        // A held item is not queued.
        let before = items[1].clone();
        assert_eq!(items[1].dequeue(&bp, T2), Step::Park);
        assert_eq!(items[1], before);
    }

    #[test]
    fn stop_on_a_queued_run_fails_it_where_it_would_start() {
        // Queued on a begun attempt: that attempt is closed as stopped, so
        // Retry starts a fresh one.
        let (bp, mut run) = running();
        run.state = RunState::Queued { since: T.into() };
        assert_eq!(run.stop(&bp, "200"), Step::Fail);
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "triage".into(),
                reason: STOPPED_REASON.into()
            }
        );
        let cur = run.current().unwrap();
        assert_eq!(
            cur.result,
            Some(StageResult::Fail {
                reason: STOPPED_REASON.into()
            })
        );
        assert_eq!(cur.finished_at.as_deref(), Some("200"));
        assert!(run.is_stopped() && !run.is_active());
        assert_eq!(
            run.retry(&bp, None, T2),
            Step::Start {
                stage: "triage".into(),
                attempt: 2
            }
        );
        // An item queued before it started: at its split target, with no
        // attempt.
        let (bp, _, mut items) = split_into(2);
        assert_eq!(items[0].stop(&bp, "200"), Step::Fail);
        assert_eq!(
            items[0].state,
            RunState::Failed {
                stage: "build".into(),
                reason: STOPPED_REASON.into()
            }
        );
        assert!(items[0].attempts.is_empty());
        // A held item is left as it is.
        let before = items[1].clone();
        assert_eq!(items[1].stop(&bp, "200"), Step::Park);
        assert_eq!(items[1], before);
    }

    #[test]
    fn stopping_an_idea_closes_the_attempt_an_item_was_queued_on() {
        let (bp, mut idea, mut items) = split_into(2);
        items[0].dequeue(&bp, T);
        // The app queued it as it was about to launch.
        items[0].state = RunState::Queued { since: T.into() };
        assert!(idea.stop_idea(&mut items, &bp, T2));
        assert!(items[0].is_stopped() && items[1].is_stopped());
        let cur = items[0].current().unwrap();
        assert_eq!(
            cur.result,
            Some(StageResult::Fail {
                reason: STOPPED_REASON.into()
            })
        );
        assert_eq!(cur.finished_at.as_deref(), Some(T2));
    }

    #[test]
    fn stopping_an_idea_stops_a_held_item_where_it_would_start() {
        // A held item with an attempt of another stage behind it (Retry held
        // it again): stopped at the stage it would start at, as a queued one
        // is, so its Retry starts there too.
        let (bp, mut idea, mut items) = split_into(2);
        let spec = idea.attempts[0].clone();
        assert_eq!(spec.stage, "spec");
        items[1].attempts.push(spec);
        assert!(idea.stop_idea(&mut items, &bp, T2));
        assert_eq!(
            items[1].state,
            RunState::Failed {
                stage: "build".into(),
                reason: STOPPED_REASON.into()
            }
        );
    }

    #[test]
    fn dequeue_of_an_unknown_stage_fails_and_closes_the_attempt() {
        // Queued on a triage attempt, under a workflow with no triage stage.
        let (_, mut run) = running();
        run.state = RunState::Queued { since: T.into() };
        assert_eq!(run.dequeue(&split_bp(), T2), Step::Fail);
        let reason = "unknown stage \"triage\"".to_string();
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "triage".into(),
                reason: reason.clone()
            }
        );
        let cur = run.current().unwrap();
        assert_eq!(cur.result, Some(StageResult::Fail { reason }));
        assert_eq!(cur.finished_at.as_deref(), Some(T2));
    }
    fn limited_run() -> (Blueprint, Run) {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        assert_eq!(run.limited("codex", "2026-11-26T12:00:00Z", T), Step::Park);
        (bp, run)
    }

    #[test]
    fn limited_is_waiting_not_active_for_the_cap() {
        let (bp, mut run) = limited_run();
        assert_eq!(
            run.state,
            RunState::Limited {
                stage: "fix".into(),
                agent: "codex".into(),
                until: "2026-11-26T12:00:00Z".into()
            }
        );
        assert!(run.is_active());
        assert!(!run.counts_toward_cap(&bp));
        assert!(!run.is_stopped());
        // It survives a restart as JSON.
        let json = serde_json::to_string(&run).unwrap();
        assert_eq!(serde_json::from_str::<Run>(&json).unwrap(), run);
        // `Limited` ends in Running the same stage, which takes a slot.
        assert_eq!(run.continue_after_limit(T2), Step::Park);
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "fix".into()
            }
        );
        assert!(run.counts_toward_cap(&bp));
        // Only a limited run continues, and only a running one is limited.
        assert_eq!(run.continue_after_limit(T2), Step::Park);
        let mut parked = run.clone();
        parked.state = RunState::Completed;
        assert_eq!(parked.limited("codex", T2, T), Step::Park);
        assert_eq!(parked.state, RunState::Completed);
        assert_eq!(parked.limit_streak, run.limit_streak);
        // A limited run can be stopped.
        let (bp, mut run) = limited_run();
        assert_eq!(run.stop(&bp, T2), Step::Fail);
        assert!(run.is_stopped());
    }

    #[test]
    fn limit_again_is_true_within_ten_minutes_of_the_continue() {
        let (_, mut run) = limited_run();
        assert!(!run.limit_again("2026-11-26T12:01:00Z"));
        run.continue_after_limit("2026-11-26T12:01:00Z");
        assert!(run.limit_again("2026-11-26T12:01:00Z"));
        assert!(run.limit_again("2026-11-26T12:10:59Z"));
        assert!(!run.limit_again("2026-11-26T12:11:00Z"));
        assert!(!run.limit_again("2026-11-26T12:00:59Z"));
        assert!(!run.limit_again("not a time"));
        // Offsets count: 07:05 at -05:00 is 12:05Z.
        assert!(run.limit_again("2026-11-26T07:05:00-05:00"));
    }

    #[test]
    fn limit_streak_counts_and_resets() {
        let (bp, mut run) = limited_run();
        assert_eq!(run.limit_streak, 1);
        run.continue_after_limit(T);
        run.limited("codex", T2, T);
        assert_eq!(run.limit_streak, 2);
        run.continue_after_limit(T);
        assert_eq!(run.limit_streak, 2);
        run.limited("codex", T2, T);
        assert_eq!(run.limit_streak, 3);
        run.continue_after_limit(T);
        run.apply_result(&bp, done("ci", &[]), T);
        assert_eq!(run.limit_streak, 0);
        // An unreadable result is a result too.
        let (_, mut run) = limited_run();
        run.continue_after_limit(T);
        run.apply_unreadable("bad", T);
        assert_eq!(run.limit_streak, 0);
    }

    /// The agents a stage could move to, in the app's order.
    const BOTH: &[&str] = &["claude-code", "codex"];

    /// A run running fix on codex, its first attempt.
    fn fix_on_codex() -> (Blueprint, Run) {
        let bp = loop_bp();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        (bp, run)
    }

    #[test]
    fn a_far_or_unshown_limit_switches_and_a_near_one_waits() {
        let (_, run) = fix_on_codex();
        let switch = |until: Option<&str>| run.limit_switch("codex", until, T, BOTH);
        // More than 30 minutes off, or no reset shown: the other agent.
        assert_eq!(switch(Some("2026-11-26T10:31:00Z")).as_deref(), Some("claude-code"));
        assert_eq!(switch(Some("2026-12-01T09:00:00Z")).as_deref(), Some("claude-code"));
        assert_eq!(switch(None).as_deref(), Some("claude-code"));
        assert_eq!(switch(Some("soon")).as_deref(), Some("claude-code"));
        // 30 minutes or less: waited out, as before.
        assert_eq!(switch(Some("2026-11-26T10:30:00Z")), None);
        assert_eq!(switch(Some("2026-11-26T10:05:00Z")), None);
        assert_eq!(switch(Some("2026-11-26T09:00:00Z")), None);
        // Offsets count: 05:45 at -05:00 is 10:45Z.
        assert_eq!(
            switch(Some("2026-11-26T05:45:00-05:00")).as_deref(),
            Some("claude-code")
        );
        // Claude Code at its limit moves to Codex.
        assert_eq!(
            run.limit_switch("claude-code", None, T, BOTH).as_deref(),
            Some("codex")
        );
    }

    #[test]
    fn no_other_agent_means_the_limit_is_waited_out() {
        let (_, mut run) = fix_on_codex();
        assert_eq!(run.limit_switch("codex", None, T, &["codex"]), None);
        assert_eq!(run.limit_switch("codex", None, T, &[]), None);
        // Only a running stage moves.
        run.limited("codex", "2026-11-27T10:00:00Z", T);
        assert_eq!(run.limit_switch("codex", None, T, BOTH), None);
    }

    #[test]
    fn switch_agent_starts_the_stage_over_on_the_other_agent() {
        let (bp, mut run) = fix_on_codex();
        run.limit_streak = 1;
        run.limit_continued_at = Some(T.into());
        let cur = run.current_mut().unwrap();
        cur.inputs.insert("note".into(), "keep it small".into());
        cur.exchanges.push(Exchange {
            question: "Which file?".into(),
            answer: "main.rs".into(),
            asked_at: "1".into(),
            answered_at: "2".into(),
        });
        let old_inputs = run.attempts[0].inputs.clone();
        // The base can change while an attempt runs: the fresh attempt
        // reads it anew.
        run.base = Some("main".into());
        assert_eq!(
            run.switch_agent(&bp, "codex", "claude-code", "3"),
            Step::Start {
                stage: "fix".into(),
                attempt: 2
            }
        );
        assert_eq!(run.state, RunState::Running { stage: "fix".into() });
        assert_eq!(run.attempts.len(), 2);
        // The attempt left keeps no result: it shows it was switched.
        assert_eq!(run.attempts[0].result, None);
        assert_eq!(run.attempts[0].switch, None);
        let cur = run.current().unwrap();
        assert_eq!(
            cur.switch,
            Some(AgentSwitch {
                from: "codex".into(),
                to: "claude-code".into()
            })
        );
        assert_eq!(cur.started_at, "3");
        // Its inputs read anew, and the answer given in place joins the
        // note the attempt left began with.
        for (name, text) in &old_inputs {
            if name != "note" {
                assert_eq!(cur.inputs.get(name), Some(text), "{name}");
            }
        }
        assert_eq!(cur.inputs.get("base").map(String::as_str), Some("main"));
        assert_eq!(run.pending_note, None);
        assert_eq!(
            cur.inputs["note"],
            "keep it small\n\nYou asked: Which file?\nThe answer: main.rs"
        );
        assert_eq!(run.limit_streak, 0);
        assert_eq!(run.limit_continued_at, None);
        assert_eq!(run.limit_left(), vec!["codex"]);
        // It survives a restart as JSON.
        let json = serde_json::to_string(&run).unwrap();
        assert_eq!(serde_json::from_str::<Run>(&json).unwrap(), run);
        // Only a running stage moves.
        let mut limited = run.clone();
        limited.limited("claude-code", T2, T);
        let before = limited.clone();
        assert_eq!(limited.switch_agent(&bp, "claude-code", "codex", "4"), Step::Park);
        assert_eq!(limited, before);
    }

    #[test]
    fn the_owner_note_is_carried_even_with_a_stage_named_feedback() {
        let (bp, run) = fix_on_codex();
        let mut a = run.current().unwrap().clone();
        a.inputs.insert("note".into(), "Use View".into());
        a.inputs.insert("feedback".into(), "the review stage's findings".into());
        // A stage named feedback: that input is its outputs, the note is
        // the owner's.
        let mut named = bp.clone();
        let any = named.stages.values().next().unwrap().clone();
        named.stages.insert("feedback".into(), any);
        assert_eq!(carried_note(&named, &a).as_deref(), Some("Use View"));
        // A feedback field: it holds the owner's note.
        a.inputs.insert("feedback".into(), "Put it in View".into());
        assert_eq!(carried_note(&bp, &a).as_deref(), Some("Put it in View"));
        a.inputs.insert("feedback".into(), "(none)".into());
        assert_eq!(carried_note(&bp, &a).as_deref(), Some("Use View"));
    }

    #[test]
    fn a_switch_at_the_largest_round_cap_still_starts() {
        let (mut bp, mut run) = fix_on_codex();
        for s in bp.stages.values_mut() {
            s.max_rounds = Some(u32::MAX);
        }
        assert!(matches!(
            run.switch_agent(&bp, "codex", "claude-code", "3"),
            Step::Start { .. }
        ));
        let fix = bp.stage("fix").unwrap();
        assert_eq!(run.round_limit(fix), Some(u32::MAX));
    }

    #[test]
    fn a_switched_stage_at_its_limit_too_waits_instead_of_switching_back() {
        let (bp, mut run) = fix_on_codex();
        run.switch_agent(&bp, "codex", "claude-code", "3");
        // Claude Code hits a far limit as well: Codex was left, so it waits.
        assert_eq!(run.limit_switch("claude-code", None, T, BOTH), None);
        // A third agent the stage has not left is still taken.
        assert_eq!(
            run.limit_switch("claude-code", None, T, &["claude-code", "codex", "pi"]).as_deref(),
            Some("pi")
        );
        run.switch_agent(&bp, "claude-code", "pi", "4");
        assert_eq!(run.limit_left(), vec!["claude-code", "codex"]);
        assert_eq!(run.limit_switch("pi", None, T, &["claude-code", "codex", "pi"]), None);
    }

    #[test]
    fn a_run_out_of_attempts_waits_instead_of_switching() {
        let (bp, mut run) = fix_on_codex();
        let filler = run.attempts[0].clone();
        while run.attempts.len() < MAX_ATTEMPTS {
            run.attempts.insert(0, filler.clone());
        }
        assert_eq!(run.limit_switch("codex", None, T, BOTH), None);
        let before = run.clone();
        assert_eq!(run.switch_agent(&bp, "codex", "claude-code", "3"), Step::Park);
        assert_eq!(run, before);
        // One short of the cap, it still switches.
        run.attempts.remove(0);
        assert_eq!(run.limit_switch("codex", None, T, BOTH).as_deref(), Some("claude-code"));
    }

    #[test]
    fn a_switch_costs_the_stage_no_round() {
        let (bp, mut run) = fix_on_codex();
        run.switch_agent(&bp, "codex", "claude-code", "3");
        assert_eq!(run.extra_rounds.get("fix"), Some(&1));
        // At its cap of 2 rounds too.
        let (bp, mut run) = fix_on_codex();
        fix_to_ci(&mut run, &bp);
        run.foreman_done(&bp, Some("red"), BTreeMap::new(), T);
        // fix is at its cap of 2 rounds.
        assert_eq!(
            run.switch_agent(&bp, "codex", "claude-code", "3"),
            Step::Start {
                stage: "fix".into(),
                attempt: 3
            }
        );
        assert_eq!(run.extra_rounds.get("fix"), Some(&1));
    }

    #[test]
    fn a_result_or_retry_starts_the_left_agents_over() {
        let (bp, mut run) = fix_on_codex();
        run.switch_agent(&bp, "codex", "claude-code", "3");
        fix_to_ci(&mut run, &bp);
        run.foreman_done(&bp, Some("red"), BTreeMap::new(), T);
        // The next round of fix starts on its own agent again, and may move
        // off it again.
        assert_eq!(run.current().unwrap().switch, None);
        assert!(run.limit_left().is_empty());
        assert_eq!(
            run.limit_switch("codex", None, T, BOTH).as_deref(),
            Some("claude-code")
        );
        // A Retry of a stage that needs you starts it on its own agent.
        let (bp, mut run) = fix_on_codex();
        run.switch_agent(&bp, "codex", "claude-code", "3");
        run.stalled(StallCause::NoResult, T);
        run.retry(&bp, None, "4");
        assert_eq!(run.current().unwrap().switch, None);
        assert!(run.limit_left().is_empty());
    }

    #[test]
    fn a_limited_switched_attempt_starts_over_on_its_new_agent() {
        // The switched-to agent's limit is waited out, and its tab is gone
        // at the reset: the fresh attempt stays on it, and the agent left
        // stays left.
        let (bp, mut run) = fix_on_codex();
        run.switch_agent(&bp, "codex", "claude-code", "3");
        run.limited("claude-code", "2026-11-26T10:20:00Z", T);
        assert!(matches!(run.retry(&bp, None, "4"), Step::Start { .. }));
        let switch = run.current().unwrap().switch.clone().unwrap();
        assert_eq!(switch.to, "claude-code");
        assert_eq!(run.limit_left(), vec!["codex", "codex"]);
        assert_eq!(run.limit_switch("claude-code", None, T, BOTH), None);
        // What the switched attempt carried over (an answer given to the
        // attempt left) reaches the attempt after it, and so does an
        // answer given to it; a note given at the Retry replaces both.
        let (bp, mut run) = fix_on_codex();
        run.current_mut().unwrap().exchanges.push(Exchange {
            question: "Which file?".into(),
            answer: "main.rs".into(),
            asked_at: "1".into(),
            answered_at: "2".into(),
        });
        run.switch_agent(&bp, "codex", "claude-code", "3");
        let carried = "You asked: Which file?\nThe answer: main.rs";
        assert_eq!(run.current().unwrap().inputs["note"], carried);
        let mut fresh = run.clone();
        fresh.limited("claude-code", "2026-11-26T10:20:00Z", T);
        fresh.retry(&bp, None, "4");
        assert_eq!(fresh.current().unwrap().inputs["note"], carried);
        let mut answered = run.clone();
        answered.current_mut().unwrap().exchanges.push(Exchange {
            question: "Tests too?".into(),
            answer: "Yes".into(),
            asked_at: "5".into(),
            answered_at: "6".into(),
        });
        answered.limited("claude-code", "2026-11-26T10:20:00Z", T);
        answered.retry(&bp, None, "7");
        assert_eq!(
            answered.current().unwrap().inputs["note"],
            format!("{carried}\n\nYou asked: Tests too?\nThe answer: Yes")
        );
        run.limited("claude-code", "2026-11-26T10:20:00Z", T);
        run.retry(&bp, Some("Mine"), "4");
        assert_eq!(run.current().unwrap().inputs["note"], "Mine");
        // A limited attempt on its own agent starts over on it.
        let (bp, mut run) = fix_on_codex();
        run.limited("codex", "2026-11-26T10:20:00Z", T);
        run.retry(&bp, None, "4");
        assert_eq!(run.current().unwrap().switch, None);
    }

    #[test]
    fn old_runs_and_workflows_load_unchanged() {
        let bp = loop_bp();
        let (run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let mut json: serde_json::Value = serde_json::to_value(&run).unwrap();
        let obj = json.as_object_mut().unwrap();
        obj.remove("limit_streak");
        obj.remove("limit_continued_at");
        obj.remove("held");
        for a in obj["attempts"].as_array_mut().unwrap() {
            a.as_object_mut().unwrap().remove("verified_change");
            a.as_object_mut().unwrap().remove("switch");
        }
        let old: Run = serde_json::from_value(json).unwrap();
        assert_eq!(old, run);
        assert_eq!(old.limit_streak, 0);
        assert_eq!(old.limit_continued_at, None);
        assert_eq!(old.held, None);
        assert_eq!(old.attempts[0].verified_change, None);
        assert_eq!(old.attempts[0].switch, None);
        // A workflow with no verify stage has nothing to hold or re-verify.
        assert_eq!(bp.verify_stage(), None);
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        assert_eq!(run.reverify(&bp, T), None);
        assert_eq!(run.attempts.len(), 1);
        run.state = RunState::Completed;
        run.held = Some(HOLD_RISK_HIGH.into());
        assert_eq!(run.retry_held(&bp, T), Step::Park);
        assert_eq!(run.held.as_deref(), Some(HOLD_RISK_HIGH));
    }

    #[test]
    fn a_catch_up_stage_routes_a_conflict_to_its_conditional_route() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let sync = || {
            let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
            run.state = RunState::Running {
                stage: "sync_base".into(),
            };
            run.attempts.push(StageAttempt {
                stage: "sync_base".into(),
                attempt: 1,
                started_at: T.into(),
                finished_at: None,
                inputs: BTreeMap::new(),
                result: None,
                corrections: 0,
                nudges: 0,
                tab_id: None,
                exchanges: Vec::new(),
                review_answers: Vec::new(),
                verified_change: None,
                switch: None,
            });
            run
        };
        let mut run = sync();
        let step = run.foreman_done(&bp, Some("conflict"), BTreeMap::new(), T);
        assert!(matches!(&step, Step::Start { stage, .. } if stage == "resolve_conflicts"));
        // After the fix, the route goes back to sync_base.
        run.apply_result(&bp, done("", &[("summary", "ok"), ("checks", "ok")]), T);
        assert!(
            matches!(&run.state, RunState::Running { stage } if stage == "sync_base"),
            "{:?}",
            run.state
        );
        // No outcome takes the plain route.
        let mut run = sync();
        let step = run.foreman_done(&bp, None, BTreeMap::new(), T);
        assert!(matches!(&step, Step::Foreman { stage } if stage == "create_pr"));
    }

    fn sync_running(bp: &Blueprint) -> Run {
        let (mut run, _) = Run::start("r1", "t1", "x", bp, BTreeMap::new(), T);
        run.state = RunState::Running {
            stage: "sync_base".into(),
        };
        run.attempts.push(StageAttempt {
            stage: "sync_base".into(),
            attempt: 1,
            started_at: T.into(),
            finished_at: None,
            inputs: BTreeMap::new(),
            result: None,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: Vec::new(),
            review_answers: Vec::new(),
            verified_change: None,
            switch: None,
        });
        run
    }

    /// A Ready PR run that hit a conflict and is at `resolve_conflicts`.
    fn resolving(bp: &Blueprint) -> Run {
        let mut run = sync_running(bp);
        let step = run.foreman_done(bp, Some(CONFLICT), conflict_outputs(&["a"]), T);
        assert!(matches!(&step, Step::Start { stage, .. } if stage == "resolve_conflicts"));
        run
    }

    fn conflict_outputs(files: &[&str]) -> BTreeMap<String, serde_json::Value> {
        BTreeMap::from([
            ("base".to_string(), serde_json::json!("origin/main")),
            ("files".to_string(), serde_json::json!(files)),
            ("rebase_in_progress".to_string(), serde_json::json!(true)),
        ])
    }

    fn resolved() -> StageResult {
        done("", &[("summary", "ok"), ("checks", "ok")])
    }

    #[test]
    fn retry_of_a_failed_conflict_stage_starts_again_at_its_sync_base() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        assert_eq!(bp.conflict_route("sync_base"), Some("resolve_conflicts"));
        assert_eq!(bp.conflict_source("resolve_conflicts"), Some("sync_base"));
        assert_eq!(bp.conflict_source("sync_base"), None);
        let mut run = resolving(&bp);
        run.apply_result(
            &bp,
            StageResult::Fail {
                reason: "stuck".into(),
            },
            T,
        );
        assert!(
            matches!(&run.state, RunState::Failed { stage, .. } if stage == "resolve_conflicts")
        );
        // The rebase was aborted: the catch-up stage runs again, keeping
        // the Retry note for the next agent stage.
        let step = run.retry(&bp, Some("keep their API"), T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
        assert!(!run.current().unwrap().inputs.contains_key("note"));
        assert_eq!(run.pending_note.as_deref(), Some("keep their API"));
        // It conflicts again: the conflict stage starts on the new state,
        // with the note.
        let step = run.foreman_done(&bp, Some(CONFLICT), conflict_outputs(&["a", "b"]), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "resolve_conflicts".into(),
                attempt: 2
            }
        );
        let cur = run.current().unwrap();
        assert!(
            cur.inputs["sync_base"].contains("\"b\""),
            "{}",
            cur.inputs["sync_base"]
        );
        assert_eq!(cur.inputs["note"], "keep their API");
        assert_eq!(run.pending_note, None);
        // Stopped there, it goes back to sync_base the same way.
        run.stop(&bp, T);
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
    }

    #[test]
    fn retry_at_the_conflict_stage_cap_grants_the_round_the_new_conflict_needs() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = resolving(&bp);
        run.apply_result(&bp, resolved(), T);
        run.foreman_done(&bp, Some(CONFLICT), conflict_outputs(&["a"]), T);
        // Round 2 of 2 fails.
        run.apply_result(
            &bp,
            StageResult::Fail {
                reason: "stuck".into(),
            },
            T,
        );
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
        assert_eq!(run.extra_rounds.get("resolve_conflicts"), Some(&1));
        assert_eq!(
            run.foreman_done(&bp, Some(CONFLICT), conflict_outputs(&["a"]), T),
            Step::Start {
                stage: "resolve_conflicts".into(),
                attempt: 3
            }
        );
    }

    #[test]
    fn retry_of_a_conflict_stage_waiting_on_you_or_a_limit_starts_it_again() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        // Waiting on the user: the rebase was kept, so the stage itself.
        let mut run = resolving(&bp);
        run.apply_result(
            &bp,
            StageResult::Ask {
                question: "which?".into(),
            },
            T,
        );
        assert!(matches!(run.state, RunState::NeedsYou { .. }));
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Start {
                stage: "resolve_conflicts".into(),
                attempt: 2
            }
        );
        // At a usage limit: the same (the app's fresh start after a limit).
        let mut run = resolving(&bp);
        run.state = RunState::Limited {
            stage: "resolve_conflicts".into(),
            agent: "claude-code".into(),
            until: T.into(),
        };
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Start {
                stage: "resolve_conflicts".into(),
                attempt: 2
            }
        );
        // A failure elsewhere starts that stage again, as before.
        let mut run = sync_running(&bp);
        run.foreman_failed("no remote", T);
        assert_eq!(
            run.retry(&bp, None, T),
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
    }

    #[test]
    fn a_foreman_stage_leaves_a_note_for_the_next_agent_stage() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = sync_running(&bp);
        run.foreman_failed("no remote", T);
        assert_eq!(
            run.retry(&bp, Some("fetch first"), T),
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
        assert!(!run.current().unwrap().inputs.contains_key("note"));
        run.foreman_done(&bp, Some(CONFLICT), conflict_outputs(&["a"]), T);
        assert_eq!(run.current().unwrap().inputs["note"], "fetch first");
    }

    #[test]
    fn route_order_does_not_matter_for_a_catch_up_stage() {
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        bp.stages.get_mut("sync_base").unwrap().to.reverse();
        assert!(bp.stage("sync_base").unwrap().to[0].when.is_some());
        let step = sync_running(&bp).foreman_done(&bp, None, BTreeMap::new(), T);
        assert!(matches!(&step, Step::Foreman { stage } if stage == "create_pr"));
        let step = sync_running(&bp).foreman_done(&bp, Some("conflict"), BTreeMap::new(), T);
        assert!(matches!(&step, Step::Start { stage, .. } if stage == "resolve_conflicts"));
    }

    #[test]
    fn only_a_catch_up_stage_passes_over_its_conditional_route() {
        // Any other foreman stage ending with no outcome takes its first
        // route, as before the catch-up stage's conflict route existed.
        let mut bp = Blueprint::builtin();
        let handoff = bp.stages.get_mut("handoff").unwrap();
        assert_eq!(handoff.does, Some(ForemanJob::Deliver));
        handoff.to = vec![
            crate::blueprint::Route {
                stage: "implement".into(),
                when: Some("again".into()),
            },
            crate::blueprint::Route {
                stage: END.into(),
                when: None,
            },
        ];
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        run.apply_result(&bp, triage("handoff"), T);
        assert_eq!(run.current().unwrap().stage, "handoff");
        let step = run.foreman_done(&bp, None, BTreeMap::new(), T);
        assert!(
            matches!(&step, Step::Start { stage, .. } if stage == "implement"),
            "{step:?}"
        );
    }

    #[test]
    fn a_conflict_with_no_conflict_route_fails_with_its_message() {
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        bp.stages.get_mut("sync_base").unwrap().to.truncate(1);
        let mut run = sync_running(&bp);
        assert_eq!(
            run.foreman_done(&bp, Some("conflict"), BTreeMap::new(), T),
            Step::Fail
        );
        assert_eq!(
            run.state,
            RunState::Failed {
                stage: "sync_base".into(),
                reason: "sync_base has no route for outcome conflict".into()
            }
        );
    }

    #[test]
    fn stop_and_retry_clear_the_limit_counters() {
        let (bp, mut run) = limited_run();
        run.continue_after_limit(T);
        run.limited("codex", T2, T);
        assert_eq!(run.limit_streak, 2);
        run.stop(&bp, T2);
        assert_eq!(
            (run.limit_streak, run.limit_continued_at.clone()),
            (0, None)
        );
        run.limit_streak = 2;
        run.limit_continued_at = Some(T.into());
        run.retry(&bp, None, T2);
        assert_eq!((run.limit_streak, run.limit_continued_at), (0, None));
    }

    #[test]
    fn a_limited_run_retries_in_a_fresh_attempt() {
        // Its agent's tab is gone at the reset: the stage starts over.
        let (bp, mut run) = limited_run();
        let before = run.attempts.len();
        assert!(
            matches!(run.retry(&bp, None, T2), Step::Start { ref stage, .. } if stage == "fix")
        );
        assert_eq!(run.attempts.len(), before + 1);
        assert_eq!(
            run.state,
            RunState::Running {
                stage: "fix".into()
            }
        );
        assert_eq!(run.limit_streak, 0);
    }

    #[test]
    fn a_queued_run_waits_at_the_stage_it_starts_at() {
        let bp = loop_bp();
        let (mut run, _) = Run::start("r1", "t1", "x", &bp, BTreeMap::new(), T);
        let begun = run.current().unwrap().stage.clone();
        run.state = RunState::Queued { since: T.into() };
        assert_eq!(run.waiting_stage(&bp), begun);
        run.attempts.clear();
        assert_eq!(run.waiting_stage(&bp), bp.start);
    }

    fn review_done(verdict: &str, next: &str) -> StageResult {
        done(
            next,
            &[("verdict", verdict), ("findings", "[]"), ("notes", "")],
        )
    }

    fn verify_broken() -> StageResult {
        done(
            "code_review_fixes",
            &[
                ("ui_change", "yes: the export button"),
                ("works", "broken"),
                ("proof", "[]"),
                (
                    "problems",
                    r#"[{"problem": "the button does nothing", "fix": "wire the handler"}]"#,
                ),
                ("risk", "medium"),
                ("risk_report", "r"),
                ("gotchas", "[]"),
            ],
        )
    }

    fn fixes_done() -> StageResult {
        done("", &[("summary", "s"), ("checks", "c")])
    }

    /// A Request to Ready PR run at its first verify, past a passed review.
    fn at_verify(bp: &Blueprint) -> Run {
        let (mut run, _) = Run::start("r1", "t1", "Add export", bp, BTreeMap::new(), T);
        run.apply_result(bp, triage("implement"), T);
        run.apply_result(bp, implement_done(), T);
        let step = run.apply_result(bp, review_done("pass", "verify"), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "verify".into(),
                attempt: 1
            }
        );
        run
    }

    /// Walk `run` from a verify that routes on to the handoff, the way
    /// Request to Ready PR does: sync_base, create_pr, monitor_ci (green).
    fn verify_to_handoff(bp: &Blueprint, run: &mut Run) {
        let step = run.apply_result(bp, verify_done("sync_base"), T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "sync_base".into()
            }
        );
        run.foreman_done(bp, None, BTreeMap::new(), T);
        run.foreman_done(bp, None, BTreeMap::new(), T);
        let step = run.foreman_done(bp, Some("green"), BTreeMap::new(), T);
        assert_eq!(
            step,
            Step::Foreman {
                stage: "handoff".into()
            }
        );
    }

    #[test]
    fn a_ready_pr_broken_verify_goes_to_fixes_and_back_through_review() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = at_verify(&bp);
        let cur = run.current().unwrap();
        assert!(cur.inputs["implement"].contains("pr_title: t"));
        assert!(cur.inputs["self_review"].contains("verdict: pass"));
        assert_eq!(cur.inputs["code_review_fixes"], "(none)");
        let step = run.apply_result(&bp, verify_broken(), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "code_review_fixes".into(),
                attempt: 1
            }
        );
        let cur = run.current().unwrap();
        assert!(cur.inputs["verify"].contains("works: broken"));
        assert!(cur.inputs["verify"].contains("wire the handler"));
        let step = run.apply_result(&bp, fixes_done(), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "self_review".into(),
                attempt: 2
            }
        );
        let step = run.apply_result(&bp, review_done("pass", "verify"), T);
        assert_eq!(
            step,
            Step::Start {
                stage: "verify".into(),
                attempt: 2
            }
        );
        // The second verify sees the fixes.
        let cur = run.current().unwrap();
        assert!(cur.inputs["code_review_fixes"].contains("summary: s"));
        // Broken again: the fixes' two-round cap still stops the run.
        run.apply_result(&bp, verify_broken(), T);
        run.apply_result(&bp, fixes_done(), T);
        run.apply_result(&bp, review_done("pass", "verify"), T);
        let step = run.apply_result(&bp, verify_broken(), T);
        assert_eq!(step, Step::Fail);
        assert!(
            matches!(&run.state, RunState::Failed { stage, .. } if stage == "code_review_fixes")
        );
        // A verify that works goes on to sync_base.
        let mut run = at_verify(&bp);
        verify_to_handoff(&bp, &mut run);
    }

    #[test]
    fn a_held_run_is_completed_and_keeps_its_reason() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = at_verify(&bp);
        // Only a running run can be held.
        let mut waiting = run.clone();
        waiting.state = RunState::NeedsYou {
            stage: "verify".into(),
            question: "q".into(),
        };
        assert_eq!(waiting.hold(HOLD_RISK_HIGH, T), Step::Park);
        assert_eq!(waiting.held, None);
        verify_to_handoff(&bp, &mut run);
        let later = "2026-11-26T12:00:00Z";
        assert_eq!(run.hold(HOLD_RISK_HIGH, later), Step::Finish);
        assert_eq!(run.state, RunState::Completed);
        assert_eq!(run.held.as_deref(), Some("Merge risk high"));
        assert!(!run.is_active());
        assert!(!run.counts_toward_cap(&bp));
        let handoff = run.current().unwrap();
        assert_eq!(handoff.stage, "handoff");
        assert_eq!(handoff.finished_at.as_deref(), Some(later));
        assert!(matches!(
            &handoff.result,
            Some(StageResult::Done { next: Some(n), .. }) if n == END
        ));
        // Held again, completed: nothing changes.
        assert_eq!(run.hold(HOLD_NO_PROOF, T), Step::Park);
        assert_eq!(run.held.as_deref(), Some(HOLD_RISK_HIGH));
        // It survives a save and a load.
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back, run);
        // A result the app set before holding is kept.
        let mut run = at_verify(&bp);
        verify_to_handoff(&bp, &mut run);
        let outputs = BTreeMap::from([("pr".to_string(), serde_json::json!("draft"))]);
        run.current_mut().unwrap().result = Some(StageResult::Done {
            next: Some(END.into()),
            outputs: outputs.clone(),
        });
        run.hold(HOLD_COULD_NOT_RUN, T);
        assert!(matches!(
            &run.current().unwrap().result,
            Some(StageResult::Done { outputs: o, .. }) if *o == outputs
        ));
        // Mark ready and Dismiss release it; it stays completed.
        run.release_hold();
        assert_eq!(run.held, None);
        assert_eq!(run.state, RunState::Completed);
        assert_eq!(HOLD_RISK_HIGH, "Merge risk high");
        assert_eq!(HOLD_NO_PROOF, "No proof of the UI change");
        assert_eq!(HOLD_COULD_NOT_RUN, "The app could not run for verification");
        assert_eq!(HOLD_NOT_ATTACHED, "Proof could not be attached");
        assert_eq!(HOLD_CHANGED, "Changed after verification");
        assert_eq!(HOLD_WORKFLOWS, "Changes CI workflows");
    }

    #[test]
    fn a_run_ended_at_its_ci_watch_is_completed_and_releases_the_chain() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let (_, _, mut a) = split_into(3);
        a[0].start_queued(&bp, T);
        // Only a running run can be ended.
        let mut waiting = a[0].clone();
        waiting.state = RunState::NeedsYou {
            stage: "implement".into(),
            question: "q".into(),
        };
        assert_eq!(waiting.foreman_end(BTreeMap::new(), T), Step::Park);
        assert!(matches!(waiting.state, RunState::NeedsYou { .. }));
        // monitor_ci has no route to the end, yet the run ends there.
        a[0].state = RunState::Running {
            stage: "monitor_ci".into(),
        };
        a[0].current_mut().unwrap().stage = "monitor_ci".into();
        let outputs = BTreeMap::from([("outcome".to_string(), serde_json::json!("merged"))]);
        let later = "2026-11-26T12:00:00Z";
        assert_eq!(a[0].foreman_end(outputs.clone(), later), Step::Finish);
        assert_eq!(a[0].state, RunState::Completed);
        assert_eq!(a[0].held, None);
        assert_eq!(a[0].marked_done_at, None);
        let cur = a[0].current().unwrap();
        assert_eq!(cur.finished_at.as_deref(), Some(later));
        assert_eq!(
            cur.result,
            Some(StageResult::Done {
                next: Some(END.into()),
                outputs,
            })
        );
        // Completed: ending it again changes nothing, and item 2 is queued.
        assert_eq!(a[0].foreman_end(BTreeMap::new(), T), Step::Park);
        assert_eq!(chain_advance(&mut a, "r1", 1, later).as_deref(), Some("r1-2"));
        assert_eq!(a[1].state, RunState::Queued { since: later.into() });
    }

    #[test]
    fn a_held_item_releases_the_chain() {
        let (bp, _, mut a) = split_into(3);
        a[0].start_queued(&bp, T);
        assert_eq!(a[0].hold(HOLD_RISK_HIGH, T), Step::Finish);
        assert_eq!(a[0].state, RunState::Completed);
        let now = "2026-11-26T12:00:00Z";
        assert_eq!(chain_advance(&mut a, "r1", 1, now).as_deref(), Some("r1-2"));
        assert_eq!(a[1].state, RunState::Queued { since: now.into() });
        assert_eq!(a[2].state, RunState::Held { on: 2 });
        // Item 2 builds; item 1 keeps its hold.
        assert!(matches!(a[1].dequeue(&bp, T), Step::Start { .. }));
        assert_eq!(a[0].held.as_deref(), Some(HOLD_RISK_HIGH));
    }

    #[test]
    fn retry_held_starts_verify_again() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = at_verify(&bp);
        verify_to_handoff(&bp, &mut run);
        // Not held: nothing to retry.
        let mut plain = run.clone();
        plain.foreman_done(&bp, None, BTreeMap::new(), T);
        assert_eq!(plain.state, RunState::Completed);
        assert_eq!(plain.retry_held(&bp, T), Step::Park);
        assert_eq!(plain.attempts.len(), run.attempts.len());
        run.hold(HOLD_NO_PROOF, T);
        let before = run.attempts.len();
        let step = run.retry_held(&bp, T);
        assert_eq!(
            step,
            Step::Start {
                stage: "verify".into(),
                attempt: 2
            }
        );
        assert_eq!(run.held, None);
        assert_eq!(run.attempts.len(), before + 1);
        assert_eq!(run.attempts_at_retry, before);
        assert!(run.is_active());
        // At verify's cap, a retry from a hold grants one more round.
        for _ in 0..2 {
            verify_to_handoff(&bp, &mut run);
            run.hold(HOLD_NO_PROOF, T);
            assert!(matches!(run.retry_held(&bp, T), Step::Start { .. }));
        }
        assert_eq!(run.attempts_of("verify"), 4);
        assert_eq!(run.extra_rounds.get("verify"), Some(&1));
    }

    #[test]
    fn reverify_stops_at_three_rounds() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        assert_eq!(bp.stage("verify").unwrap().max_rounds, Some(3));
        let mut run = at_verify(&bp);
        // Not at the handoff: no re-verify.
        assert_eq!(run.reverify(&bp, T), None);
        verify_to_handoff(&bp, &mut run);
        for attempt in 2..=3 {
            let step = run.reverify(&bp, T);
            assert_eq!(
                step,
                Some(Step::Start {
                    stage: "verify".into(),
                    attempt
                })
            );
            // The handoff it left routed to verify.
            let handoff = &run.attempts[run.attempts.len() - 2];
            assert_eq!(handoff.stage, "handoff");
            assert!(matches!(
                &handoff.result,
                Some(StageResult::Done { next: Some(n), .. }) if n == "verify"
            ));
            verify_to_handoff(&bp, &mut run);
        }
        // Three verify rounds: the caller holds the run instead.
        let before = run.clone();
        assert_eq!(run.reverify(&bp, T), None);
        assert_eq!(run, before);
        assert_eq!(run.hold(HOLD_CHANGED, T), Step::Finish);
        assert_eq!(run.held.as_deref(), Some("Changed after verification"));
    }

    #[test]
    fn reverify_holds_before_the_run_wide_cap() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = at_verify(&bp);
        verify_to_handoff(&bp, &mut run);
        // Well below the cap: 8 attempts used, a lap fits.
        assert_eq!(run.attempts.len(), 8);
        let mut below = run.clone();
        assert!(matches!(
            below.reverify(&bp, T),
            Some(Step::Start { ref stage, attempt: 2 }) if stage == "verify"
        ));
        // Pad the run with fix rounds until only 4 attempts remain: the lap
        // would fail the run, so there is no re-verify and nothing changes.
        let filler = run.attempts[0].clone();
        let at_handoff = run.attempts.pop().unwrap();
        while run.attempts.len() < MAX_ATTEMPTS - REVERIFY_LAP {
            run.attempts.push(StageAttempt {
                stage: "ci_fixes".into(),
                ..filler.clone()
            });
        }
        run.attempts.push(at_handoff.clone());
        assert_eq!(MAX_ATTEMPTS - run.attempts.len(), REVERIFY_LAP - 1);
        let before = run.clone();
        assert_eq!(run.reverify(&bp, T), None);
        assert_eq!(run, before);
        // Exactly a lap left: it fits, and reaches the handoff again.
        run.attempts.remove(run.attempts.len() - 2);
        assert_eq!(MAX_ATTEMPTS - run.attempts.len(), REVERIFY_LAP);
        assert!(matches!(run.reverify(&bp, T), Some(Step::Start { .. })));
        verify_to_handoff(&bp, &mut run);
        assert_eq!(run.attempts.len(), MAX_ATTEMPTS);
        // The cap counts from the last Retry.
        let mut retried = before.clone();
        retried.attempts_at_retry = 10;
        assert!(matches!(retried.reverify(&bp, T), Some(Step::Start { .. })));
    }
}
