//! The always-on conductor: a 3D maestro who stays on screen, beats time
//! while an agent works, holds his baton up while one waits on you, bows when
//! one finishes, and narrates what it is doing ("(app) Editing main.rs · 42s").
//!
//! Split three ways so most of it is testable without a window:
//! - [`scene`] renders the frames (pure CPU, no gpui);
//! - [`activity`] reads what a Claude Code agent is doing from its transcript;
//! - this module is the state machine: which agents are active, which one he
//!   is following, which frame to show, and what the caption says. The
//!   workspace drives it with a timer and renders [`View`].

pub mod activity;
pub mod scene;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_runtime::{AgentKind, AgentState, WaitReason};

use activity::{Activity, Doing};
use scene::{BOW_FRAMES, CONDUCT_FRAMES, Pose};

/// What an agent's indicator shows: its spinner's glyph follows what it is
/// doing, or what it is waiting on you for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// Idle, unknown, or not there: no indicator.
    Rest,
    /// Working. `None` when nothing says on what (an agent whose hook
    /// reports no tools): the plain spinner.
    Working(Option<Doing>),
    /// Waiting on your answer to a question or a plan it put to you. Claude
    /// Code stays "running" while one is open; a wait that follows it (a
    /// notification about the same dialog) is still that question.
    Asking,
    Waiting(WaitReason),
}

impl Look {
    /// It needs you: waiting, or asking you something mid-turn (Claude Code
    /// stays "running" while its question is open).
    pub fn needs_you(self) -> bool {
        matches!(self, Look::Waiting(_) | Look::Asking)
    }
}

/// One frame of the beat pattern. 24 per bar ≈ 143 bpm in 4/4: brisk, but
/// slow enough that the arc reads as a gesture rather than a flicker.
const BEAT_FRAME: Duration = Duration::from_millis(70);
const BOW_FRAME: Duration = Duration::from_millis(85);
const BLINK: Duration = Duration::from_millis(140);
/// How many agents the bubble lists before summarizing the rest.
pub const MAX_LINES: usize = 3;
/// How often the working agents' transcripts are re-read.
const ACTIVITY_EVERY: Duration = Duration::from_millis(900);
/// How long a "finished" / "needs you" announcement holds its line.
const ANNOUNCE_FOR: Duration = Duration::from_secs(8);

/// A terminal tab, or the worktree-wide status of a legacy writer.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct AgentTarget {
    pub root: PathBuf,
    pub tab_id: Option<u64>,
}

impl AgentTarget {
    pub fn new(root: &Path, tab_id: Option<u64>) -> Self {
        Self {
            root: root.to_path_buf(),
            tab_id,
        }
    }
}

/// What the conductor knows about one agent.
struct Tracked {
    kind: AgentKind,
    /// "(repo)" or "(repo · worktree)", resolved when the signal arrives.
    label: String,
    state: AgentState,
    reason: WaitReason,
    /// When the current turn started; the caption's counter.
    since: Option<Instant>,
    session_file: Option<PathBuf>,
    /// The tool its hook last said it was about to run.
    tool: Option<agent_runtime::ToolCall>,
    /// It put a question or a plan to you and you haven't answered: kept
    /// through a wait that follows, cleared once it works on or stops.
    asking: bool,
    /// When its status record last changed (state or timestamp): every
    /// observed signal is one, as the watcher drops repeats.
    signaled_at: Instant,
}

/// An event he's announcing for one agent, in place of its usual line.
struct Announcement {
    target: AgentTarget,
    label: String,
    text: String,
    nav: String,
    until: Instant,
}

/// What to draw this tick.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// Index into the rendered frames.
    pub frame: usize,
    /// At most [`MAX_LINES`], announcements first, then the agent you're
    /// looking at, then the rest (waiting on you before running).
    pub lines: Vec<Caption>,
    /// Active agents that didn't fit.
    pub more: usize,
    pub running: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    /// "(repo)" / "(repo · worktree)".
    pub label: String,
    pub text: String,
    /// How long a named activity has run ("4m 51s"), drawn after `text` as
    /// " · 4m 51s". Kept apart so cutting a long `text` to fit never hides it.
    /// `None` when there is no time or `text` already says it ("Thinking
    /// for 37s…").
    pub elapsed: Option<String>,
    /// Where clicking the line goes (an alert nav id); empty for nowhere.
    pub nav: String,
    /// A "finished" / "needs you" event rather than a live status.
    pub announcement: bool,
    /// Worth interrupting you for: an announcement, or an agent waiting on
    /// you. Live "working…" lines are not.
    pub urgent: bool,
    /// What its spinner draws; [`Look::Rest`] for an announcement.
    pub look: Look,
}

impl View {
    /// Whether the bubble has something for you, rather than only progress.
    pub fn needs_you(&self) -> bool {
        self.lines.iter().any(|l| l.urgent)
    }
}

pub struct Conductor {
    agents: HashMap<AgentTarget, Tracked>,
    /// Newest first.
    announcements: Vec<Announcement>,
    bow_started: Option<Instant>,
    clock: Instant,
    blink_until: Option<Instant>,
    next_blink: Instant,
    seed: u64,
    activity: HashMap<AgentTarget, Activity>,
    activity_read: Option<Instant>,
    /// What each activity was last read from: the transcript's length and
    /// mtime, and the announced tool. Unchanged means the read is skipped.
    activity_source: HashMap<AgentTarget, ActivitySource>,
    /// Waiting agents you've already gone to see: they leave the bubble
    /// (and stop his cue) until they wait on you again.
    seen: HashSet<AgentTarget>,
    /// The agent tab you were looking at last tick.
    last_selected: Option<AgentTarget>,
}

impl Default for Conductor {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            agents: HashMap::new(),
            announcements: Vec::new(),
            bow_started: None,
            clock: now,
            blink_until: None,
            next_blink: now + Duration::from_millis(1800),
            seed: 0x9E37_79B9_7F4A_7C15,
            activity: HashMap::new(),
            activity_read: None,
            activity_source: HashMap::new(),
            seen: HashSet::new(),
            last_selected: None,
        }
    }
}

/// How urgent a state is, for picking one agent to stand for several.
fn state_rank(state: AgentState) -> u8 {
    match state {
        AgentState::Unknown => 0,
        AgentState::Idle => 1,
        AgentState::Running => 2,
        AgentState::Waiting => 3,
    }
}

/// What an activity was read from; see [`Conductor::activity_source`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct ActivitySource {
    len: u64,
    modified: std::time::SystemTime,
    tool_id: Option<String>,
}

impl ActivitySource {
    /// `None` without a transcript to stat: then there is nothing to skip.
    fn of(transcript: Option<&Path>, tool: Option<&agent_runtime::ToolCall>) -> Option<Self> {
        let meta = std::fs::metadata(transcript?).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            tool_id: tool.and_then(|call| call.id.clone()),
        })
    }
}

/// One working agent's transcript to read for its activity.
pub struct ActivityJob {
    target: AgentTarget,
    tool: Option<agent_runtime::ToolCall>,
    transcript: Option<PathBuf>,
    /// What it was last read from.
    last: Option<ActivitySource>,
}

/// What [`read_activity`] found for an [`ActivityJob`].
pub struct ActivityRead {
    target: AgentTarget,
    /// The tool announced when the job was made.
    tool: Option<agent_runtime::ToolCall>,
    /// `None`: unchanged since its last read. Otherwise the activity, and
    /// what it was read from (`None` when the read failed, so the next round
    /// tries again).
    outcome: Option<(Activity, Option<ActivitySource>)>,
}

/// Read a job's transcript (file I/O: keep it off the UI thread).
pub fn read_activity(job: ActivityJob) -> ActivityRead {
    let source = ActivitySource::of(job.transcript.as_deref(), job.tool.as_ref());
    let outcome = if source.is_some() && source == job.last {
        None
    } else {
        let tail = job.transcript.as_deref().map(activity::read_tail);
        // A transcript that couldn't be read this time isn't remembered as
        // read: the next refresh tries it again, changed or not.
        let unread = matches!(tail, Some(None));
        // Nothing readable yet (no transcript, or nothing in it this build
        // knows): a working Claude Code agent is thinking.
        let activity = activity::from_tail(job.tool.as_ref(), tail.flatten().as_deref())
            .unwrap_or_else(|| Activity::new(Doing::Thinking, "Thinking"));
        Some((activity, source.filter(|_| !unread)))
    };
    ActivityRead {
        target: job.target,
        tool: job.tool,
        outcome,
    }
}

/// "42s", "1m 23s", "2h 05m".
pub fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    }
}

impl Conductor {
    /// Record an agent's state change. `label` says who it is.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        target: &AgentTarget,
        kind: AgentKind,
        state: AgentState,
        reason: WaitReason,
        session_file: Option<PathBuf>,
        tool: Option<agent_runtime::ToolCall>,
        label: String,
        now: Instant,
    ) -> Option<AgentState> {
        // A reattached hook can start writing tab records mid-turn after an
        // app update. Move its legacy status across when the transcript matches.
        let legacy = AgentTarget::new(&target.root, None);
        let legacy_state = if target.tab_id.is_some()
            && session_file.is_some()
            && self
                .agents
                .get(&legacy)
                .is_some_and(|tracked| tracked.kind == kind && tracked.session_file == session_file)
        {
            self.remove(&legacy)
        } else {
            None
        };
        let previous = self
            .state(target)
            .or(legacy_state.as_ref().map(|tracked| tracked.state));
        let t = self
            .agents
            .entry(target.clone())
            .or_insert_with(|| Tracked {
                kind: kind.clone(),
                label: label.clone(),
                state,
                reason,
                since: legacy_state.and_then(|tracked| tracked.since),
                session_file: None,
                tool: None,
                asking: false,
                signaled_at: now,
            });
        t.signaled_at = now;
        t.kind = kind;
        t.label = label;
        t.reason = reason;
        if session_file.is_some() {
            t.session_file = session_file;
        }
        // The announced tool is the live answer at once; the transcript, read
        // on the next refresh, says when it finished. A Claude Code turn with
        // no tool yet has just been prompted: it is thinking.
        if state == AgentState::Running {
            match &tool {
                Some(call) => {
                    self.activity
                        .insert(target.clone(), Activity::of_tool(&call.name, &call.input));
                }
                None if t.kind == AgentKind::ClaudeCode => {
                    self.activity
                        .insert(target.clone(), Activity::new(Doing::Thinking, "Thinking"));
                }
                None => {
                    self.activity.remove(target);
                }
            }
        }
        t.asking = match state {
            AgentState::Running => tool
                .as_ref()
                .is_some_and(|call| activity::classify_tool(&call.name) == Doing::AskingYou),
            AgentState::Waiting => t.asking,
            AgentState::Idle | AgentState::Unknown => false,
        };
        t.tool = tool;
        // Re-read promptly: a new tool is news.
        self.activity_read = None;
        t.since = match state {
            // A turn's clock starts on its first Running and keeps going
            // through Claude's repeated PreToolUse refreshes and through a
            // permission wait mid-turn. A wait that follows an idle (the
            // agent parked at its prompt) starts nothing.
            AgentState::Running => t.since.or(Some(now)),
            AgentState::Waiting => t.since,
            _ => None,
        };
        if state != AgentState::Running {
            self.activity.remove(target);
            self.activity_source.remove(target);
        }
        // Seeing a wait only dismisses that wait: a fresh one (or the agent
        // moving on) brings it back. Repeated Waiting refreshes keep it seen.
        if state != AgentState::Waiting || t.state != AgentState::Waiting {
            self.seen.remove(target);
        }
        // Back to work: a stale "finished" line for it would now be a lie.
        if state == AgentState::Running {
            self.announcements.retain(|a| &a.target != target);
        }
        t.state = state;
        previous
    }

    /// The transcripts to read for the working Claude Code agents' activity,
    /// at most every [`ACTIVITY_EVERY`]. Read them with [`read_activity`] off
    /// the UI thread and hand the results to [`Self::apply_activity`]: the
    /// spinners and the caption both follow what they say.
    pub fn activity_jobs(&mut self, now: Instant) -> Vec<ActivityJob> {
        if self
            .activity_read
            .is_some_and(|t| now.duration_since(t) < ACTIVITY_EVERY)
        {
            return Vec::new();
        }
        self.activity_read = Some(now);
        self.agents
            .iter()
            .filter(|(_, t)| t.state == AgentState::Running && t.kind == AgentKind::ClaudeCode)
            .map(|(target, t)| ActivityJob {
                target: target.clone(),
                tool: t.tool.clone(),
                transcript: t.session_file.clone(),
                last: self.activity_source.get(target).cloned(),
            })
            .collect()
    }

    /// Take in transcript reads from [`Self::activity_jobs`]. A read made for
    /// an agent that has since stopped, or announced another tool, is
    /// dropped: the next round reads it afresh.
    pub fn apply_activity(&mut self, reads: Vec<ActivityRead>) {
        for read in reads {
            let current = self.agents.get(&read.target).is_some_and(|t| {
                t.state == AgentState::Running
                    && t.kind == AgentKind::ClaudeCode
                    && t.tool == read.tool
            });
            if !current {
                continue;
            }
            let Some((activity, source)) = read.outcome else {
                continue;
            };
            self.activity.insert(read.target.clone(), activity);
            match source {
                Some(source) => self.activity_source.insert(read.target, source),
                None => self.activity_source.remove(&read.target),
            };
        }
    }

    /// [`Self::activity_jobs`], read and applied in place.
    #[cfg(test)]
    pub fn refresh_activity(&mut self, now: Instant) {
        let reads = self.activity_jobs(now).into_iter().map(read_activity).collect();
        self.apply_activity(reads);
    }

    /// What `target`'s indicator shows.
    pub fn look(&self, target: &AgentTarget) -> Look {
        self.agents
            .get(target)
            .map_or(Look::Rest, |t| self.look_of(target, t))
    }

    /// The caption for what `target` is doing ("Editing main.rs"), while it
    /// works.
    pub fn activity_text(&self, target: &AgentTarget) -> Option<&str> {
        self.activity.get(target).map(|a| a.text.as_str())
    }

    /// The indicator for every agent under `root` that `keep` accepts: one
    /// that needs you first (an open question counts, though its hook says
    /// "running"), then by state as [`Self::root_state_where`] ranks it, and
    /// among equals the one that reported last.
    pub fn root_look_where(&self, root: &Path, keep: impl Fn(&AgentTarget) -> bool) -> Look {
        self.agents
            .iter()
            .filter(|(target, _)| target.root == root && keep(target))
            .map(|(target, t)| (self.look_of(target, t), t, target))
            .max_by_key(|(look, t, target)| {
                (look.needs_you(), state_rank(t.state), t.signaled_at, target.tab_id)
            })
            .map_or(Look::Rest, |(look, _, _)| look)
    }

    fn look_of(&self, target: &AgentTarget, t: &Tracked) -> Look {
        match t.state {
            // The transcript says when the question was answered: the
            // activity moves on to thinking, and so does the look.
            AgentState::Running => match self.activity.get(target).map(|a| a.doing) {
                Some(Doing::AskingYou) => Look::Asking,
                doing => Look::Working(doing),
            },
            AgentState::Waiting if t.asking => Look::Asking,
            AgentState::Waiting => Look::Waiting(t.reason),
            AgentState::Idle | AgentState::Unknown => Look::Rest,
        }
    }

    pub fn state(&self, target: &AgentTarget) -> Option<AgentState> {
        self.agents.get(target).map(|tracked| tracked.state)
    }

    /// When `target`'s status record last changed: its last hook activity.
    pub fn signaled_at(&self, target: &AgentTarget) -> Option<Instant> {
        self.agents.get(target).map(|tracked| tracked.signaled_at)
    }

    pub fn selection_target(
        &self,
        target: AgentTarget,
        kind: &AgentKind,
        sole_kind_owner: bool,
    ) -> AgentTarget {
        if self.agents.contains_key(&target) || !sole_kind_owner {
            return target;
        }
        let legacy = AgentTarget::new(&target.root, None);
        if self
            .agents
            .get(&legacy)
            .is_some_and(|tracked| &tracked.kind == kind)
        {
            return legacy;
        }
        target
    }

    /// The tab id of a waiting agent under `root`, when that wait is tagged
    /// with a tab. A legacy untagged wait returns `None` so navigation stays
    /// kind-based.
    #[cfg(test)]
    pub fn waiting_tab(&self, root: &Path) -> Option<u64> {
        self.waiting_tab_where(root, |_| true)
    }

    /// [`Self::waiting_tab`] over only the agents `keep` accepts: a
    /// finished factory stage's tab, say, is left out.
    pub fn waiting_tab_where(&self, root: &Path, keep: impl Fn(&AgentTarget) -> bool) -> Option<u64> {
        self.agents
            .iter()
            .filter(|(target, tracked)| {
                target.root == root && tracked.state == AgentState::Waiting && keep(target)
            })
            .filter_map(|(target, _)| target.tab_id)
            .min()
    }

    /// The state of every agent under `root` together: the most urgent one.
    /// The app counts through [`Self::root_state_where`], which can leave
    /// tabs out.
    #[cfg(test)]
    pub fn root_state(&self, root: &Path) -> AgentState {
        self.root_state_where(root, |_| true)
    }

    /// [`Self::root_state`] over only the agents under `root` that `keep`
    /// accepts: a finished factory stage's tab, say, is left out.
    pub fn root_state_where(&self, root: &Path, keep: impl Fn(&AgentTarget) -> bool) -> AgentState {
        self.agents
            .iter()
            .filter(|(target, _)| target.root == root && keep(target))
            .map(|(_, tracked)| tracked.state)
            .max_by_key(|state| state_rank(*state))
            .unwrap_or(AgentState::Unknown)
    }

    pub fn active_targets(&self) -> impl Iterator<Item = &AgentTarget> {
        self.agents.iter().filter_map(|(target, tracked)| {
            matches!(tracked.state, AgentState::Running | AgentState::Waiting).then_some(target)
        })
    }

    /// Closing a tab or losing its process is different from a finished turn.
    pub fn stopped(&mut self, target: &AgentTarget) {
        self.remove(target);
    }

    fn remove(&mut self, target: &AgentTarget) -> Option<Tracked> {
        self.activity.remove(target);
        self.activity_source.remove(target);
        self.seen.remove(target);
        self.announcements.retain(|a| &a.target != target);
        self.agents.remove(target)
    }

    pub fn forget_root(&mut self, root: &Path) {
        let targets: Vec<_> = self
            .agents
            .keys()
            .filter(|target| target.root == root)
            .cloned()
            .collect();
        for target in targets {
            self.stopped(&target);
        }
    }

    /// Show `text` for `root`'s agent for a while. A finish also takes a bow.
    pub fn announce(
        &mut self,
        target: &AgentTarget,
        label: String,
        text: String,
        nav: String,
        bow: bool,
        now: Instant,
    ) {
        self.announcements.retain(|a| &a.target != target);
        self.announcements.insert(
            0,
            Announcement {
                target: target.clone(),
                label,
                text,
                nav,
                until: now + ANNOUNCE_FOR,
            },
        );
        if bow {
            self.bow_started = Some(now);
        }
    }

    /// You checked on `root`'s agent (navigated to it, or clicked its line):
    /// drop its "finished" line, and its "needs you" until it next waits.
    pub fn dismiss(&mut self, target: &AgentTarget) {
        self.announcements.retain(|a| &a.target != target);
        if self
            .agents
            .get(target)
            .is_some_and(|t| t.state == AgentState::Waiting)
        {
            self.seen.insert(target.clone());
        }
    }

    /// Waiting on you, and not yet seen.
    fn waiting(&self, path: &AgentTarget, t: &Tracked) -> bool {
        t.state == AgentState::Waiting && !self.seen.contains(path)
    }

    /// Active agents in display order: the one you're looking at, then those
    /// waiting on you, then the running ones; ties by path, so lines don't
    /// shuffle between ticks.
    fn active(&self, selected: Option<&AgentTarget>) -> Vec<AgentTarget> {
        let mut v: Vec<&AgentTarget> = self
            .agents
            .iter()
            .filter(|(p, t)| t.state == AgentState::Running || self.waiting(p, t))
            .map(|(p, _)| p)
            .collect();
        v.sort_by_key(|p| {
            (
                Some(*p) != selected,
                self.agents[*p].state != AgentState::Waiting,
                (*p).clone(),
            )
        });
        v.into_iter().cloned().collect()
    }

    fn rand(&mut self) -> u64 {
        // xorshift: plenty for blink timing.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }

    /// What the line says, and the elapsed time to draw after it; see
    /// [`Caption::elapsed`].
    fn status_text(&self, path: &AgentTarget, now: Instant) -> (String, Option<String>) {
        let t = &self.agents[path];
        let elapsed = t.since.map(|s| format_elapsed(now.duration_since(s)));
        match t.state {
            AgentState::Waiting => match t.reason {
                WaitReason::PermissionPrompt => ("Needs your OK".to_string(), None),
                _ => ("Waiting on you".to_string(), None),
            },
            _ => {
                let fallback = if t.kind == AgentKind::ClaudeCode {
                    "Thinking"
                } else {
                    "Working"
                };
                let doing = self.activity.get(path).map_or(fallback, |a| a.text.as_str());
                match (doing, elapsed) {
                    ("Thinking" | "Working", Some(e)) => (format!("{doing} for {e}…"), None),
                    (_, e) => (format!("{doing}…"), e),
                }
            }
        }
    }

    /// Advance timers and work out what to draw. `selected` is the worktree
    /// the user is looking at; `nav_for` maps an agent's root to its alert id.
    pub fn tick(
        &mut self,
        now: Instant,
        selected: Option<&AgentTarget>,
        nav_for: impl Fn(&AgentTarget, &AgentKind) -> String,
    ) -> View {
        // Blinking: a short close every 2–5.5 s, now and then a double.
        if self.blink_until.is_some_and(|u| now >= u) {
            self.blink_until = None;
        }
        if self.blink_until.is_none() && now >= self.next_blink {
            self.blink_until = Some(now + BLINK);
            let r = self.rand();
            self.next_blink = if r.is_multiple_of(5) {
                now + Duration::from_millis(320)
            } else {
                now + Duration::from_millis(2000 + r % 3500)
            };
        }
        let eyes_open = self.blink_until.is_none();
        self.announcements.retain(|a| now < a.until);
        // Arriving at an agent is checking on it. Only the arrival counts: a
        // wait that starts while you're already there still shows.
        if selected != self.last_selected.as_ref() {
            self.last_selected = selected.cloned();
            if let Some(p) = selected {
                self.dismiss(p);
            }
        }

        // Announcements take their agent's place; everyone else follows.
        let active: Vec<AgentTarget> = self
            .active(selected)
            .into_iter()
            .filter(|p| !self.announcements.iter().any(|a| &a.target == p))
            .collect();
        let total = self.announcements.len() + active.len();
        let room = MAX_LINES.saturating_sub(self.announcements.len().min(MAX_LINES));
        let shown: Vec<AgentTarget> = active.iter().take(room).cloned().collect();


        let bowing = self.bow_started.and_then(|s| {
            let f = (now.duration_since(s).as_millis() / BOW_FRAME.as_millis()) as usize;
            (f < BOW_FRAMES).then_some(f)
        });
        if bowing.is_none() {
            self.bow_started = None;
        }
        // One conductor for the whole orchestra. While anyone plays he keeps
        // the beat — the music doesn't stop because one player needs you —
        // and raises his free hand to cue you if someone's waiting. The
        // baton only stops, held up, when the waiting is all that's left.
        let running = self
            .agents
            .values()
            .filter(|t| t.state == AgentState::Running)
            .count();
        let any_waiting = self.agents.iter().any(|(p, t)| self.waiting(p, t));
        let beat = (now.duration_since(self.clock).as_millis() / BEAT_FRAME.as_millis()) as usize
            % CONDUCT_FRAMES;
        let pose = match (bowing, running > 0, any_waiting) {
            (Some(f), _, _) => Pose::Bow(f),
            (None, true, true) => Pose::ConductCue(beat),
            (None, true, false) => Pose::Conduct(beat),
            (None, false, true) => Pose::Cue,
            (None, false, false) => Pose::Rest,
        };

        let mut lines: Vec<Caption> = self
            .announcements
            .iter()
            .take(MAX_LINES)
            .map(|a| Caption {
                label: a.label.clone(),
                text: a.text.clone(),
                elapsed: None,
                nav: a.nav.clone(),
                announcement: true,
                urgent: true,
                look: Look::Rest,
            })
            .collect();
        for path in &shown {
            let t = &self.agents[path];
            let (text, elapsed) = self.status_text(path, now);
            lines.push(Caption {
                label: t.label.clone(),
                text,
                elapsed,
                nav: nav_for(path, &t.kind),
                announcement: false,
                urgent: t.state == AgentState::Waiting,
                look: self.look_of(path, t),
            });
        }

        View {
            frame: scene::frame_index(pose, eyes_open || matches!(pose, Pose::Bow(_))),
            more: total.saturating_sub(lines.len()),
            running,
            lines,
        }
    }

    /// How soon the next tick matters: fast while there's motion, slower at
    /// rest where only blinks and the seconds counter change.
    pub fn tick_interval(&self) -> Duration {
        let moving = self.bow_started.is_some()
            || self.agents.values().any(|t| t.state == AgentState::Running);
        if moving {
            BEAT_FRAME
        } else {
            Duration::from_millis(100)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(root: &str) -> AgentTarget {
        AgentTarget::new(Path::new(root), None)
    }

    fn conductor_with(root: &str, state: AgentState, now: Instant) -> Conductor {
        let mut c = Conductor::default();
        c.observe(
            &target(root),
            AgentKind::Codex,
            state,
            WaitReason::None,
            None,
            None,
            "(app)".into(),
            now,
        );
        c
    }

    #[test]
    fn elapsed_formats() {
        assert_eq!(format_elapsed(Duration::from_secs(9)), "9s");
        assert_eq!(format_elapsed(Duration::from_secs(83)), "1m 23s");
        assert_eq!(format_elapsed(Duration::from_secs(7500)), "2h 05m");
    }

    #[test]
    fn a_running_agent_conducts_and_counts() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Running, t0);
        let v = c.tick(t0 + Duration::from_secs(83), None, |_, _| String::new());
        let cap = v.lines[0].clone();
        assert_eq!(cap.label, "(app)");
        assert_eq!(cap.text, "Working for 1m 23s…");
        assert_eq!(cap.elapsed, None, "a bare working line keeps its time in its text");
        assert_eq!(v.running, 1);
        assert!(v.frame < CONDUCT_FRAMES * 2, "conducting frames come first");
    }

    #[test]
    fn every_signal_stamps_the_records_last_change() {
        let t0 = Instant::now();
        let target = AgentTarget::new(Path::new("/worktree"), Some(3));
        let mut conductor = Conductor::default();
        assert_eq!(conductor.signaled_at(&target), None);
        let observe = |conductor: &mut Conductor, state, now| {
            conductor.observe(
                &target,
                AgentKind::ClaudeCode,
                state,
                WaitReason::None,
                None,
                None,
                "(app)".into(),
                now,
            )
        };
        observe(&mut conductor, AgentState::Running, t0);
        assert_eq!(conductor.signaled_at(&target), Some(t0));
        // A repeated Running (a new timestamp) is hook activity too.
        let later = t0 + Duration::from_secs(5);
        observe(&mut conductor, AgentState::Running, later);
        assert_eq!(conductor.signaled_at(&target), Some(later));
    }

    #[test]
    fn a_waiting_tab_is_named_even_when_an_earlier_tab_is_running() {
        let now = Instant::now();
        let root = Path::new("/worktree");
        let mut conductor = Conductor::default();
        let observe = |conductor: &mut Conductor, id, state| {
            conductor.observe(
                &AgentTarget::new(root, Some(id)),
                AgentKind::Codex,
                state,
                WaitReason::None,
                None,
                None,
                "(app)".into(),
                now,
            )
        };
        observe(&mut conductor, 7, AgentState::Running);
        observe(&mut conductor, 8, AgentState::Waiting);
        assert_eq!(conductor.waiting_tab(root), Some(8));
        observe(&mut conductor, 9, AgentState::Waiting);
        assert_eq!(conductor.waiting_tab_where(root, |t| t.tab_id != Some(8)), Some(9));
        assert_eq!(conductor.waiting_tab_where(root, |_| false), None);
        assert_eq!(conductor.root_state(root), AgentState::Waiting);
    }

    fn call(name: &str, input: serde_json::Value) -> Option<agent_runtime::ToolCall> {
        Some(agent_runtime::ToolCall { name: name.into(), id: None, input })
    }

    #[test]
    fn a_long_activity_keeps_its_elapsed_time_apart() {
        // The bubble cuts a long activity short to fit; the time it has run
        // is its own part, so the cut never takes it.
        let t0 = Instant::now();
        let target = AgentTarget::new(Path::new("/wt"), None);
        let mut c = Conductor::default();
        c.observe(
            &target,
            AgentKind::ClaudeCode,
            AgentState::Running,
            WaitReason::None,
            None,
            call("Bash", serde_json::json!({ "command": "python3 <<'EOF'\nprint(1)\nEOF" })),
            "(app)".into(),
            t0,
        );
        let v = c.tick(t0 + Duration::from_secs(291), None, |_, _| String::new());
        let cap = &v.lines[0];
        assert!(cap.text.starts_with("Running python3"), "{}", cap.text);
        assert!(cap.text.ends_with('…'), "{}", cap.text);
        assert!(!cap.text.contains("4m 51s"), "{}", cap.text);
        assert_eq!(cap.elapsed.as_deref(), Some("4m 51s"));
    }

    #[test]
    fn the_look_follows_the_announced_tool_and_the_wait() {
        let now = Instant::now();
        let target = AgentTarget::new(Path::new("/wt"), Some(3));
        let mut c = Conductor::default();
        let observe = |c: &mut Conductor, state, reason, tool| {
            c.observe(&target, AgentKind::ClaudeCode, state, reason, None, tool, "(app)".into(), now)
        };
        assert_eq!(c.look(&target), Look::Rest);
        // Prompted, no tool yet: thinking, and still so once a refresh finds
        // no transcript to read.
        observe(&mut c, AgentState::Running, WaitReason::None, None);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::Thinking)));
        c.refresh_activity(now);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::Thinking)));
        observe(
            &mut c,
            AgentState::Running,
            WaitReason::None,
            call("Bash", serde_json::json!({ "command": "cargo test" })),
        );
        assert_eq!(c.look(&target), Look::Working(Some(Doing::RunningCode)));
        assert_eq!(c.activity_text(&target), Some("Running cargo test"));
        observe(&mut c, AgentState::Running, WaitReason::None, call("AskUserQuestion", serde_json::json!({})));
        assert_eq!(c.look(&target), Look::Asking);
        assert!(c.look(&target).needs_you());
        // A notification about that open question is still the question.
        observe(&mut c, AgentState::Waiting, WaitReason::PermissionPrompt, None);
        assert_eq!(c.look(&target), Look::Asking);
        // Working on, then a real permission prompt: the padlock.
        observe(&mut c, AgentState::Running, WaitReason::None, call("Edit", serde_json::json!({})));
        assert_eq!(c.look(&target), Look::Working(Some(Doing::Writing)));
        observe(&mut c, AgentState::Waiting, WaitReason::PermissionPrompt, None);
        assert_eq!(c.look(&target), Look::Waiting(WaitReason::PermissionPrompt));
        assert_eq!(c.activity_text(&target), None);
        observe(&mut c, AgentState::Idle, WaitReason::TurnComplete, None);
        assert_eq!(c.look(&target), Look::Rest);
    }

    #[test]
    fn an_agent_that_reports_no_tools_gets_the_plain_spinner() {
        let now = Instant::now();
        let target = AgentTarget::new(Path::new("/wt"), Some(4));
        let mut c = Conductor::default();
        c.observe(&target, AgentKind::Codex, AgentState::Running, WaitReason::None, None, None, "(app)".into(), now);
        assert_eq!(c.look(&target), Look::Working(None));
        c.observe(
            &target,
            AgentKind::Codex,
            AgentState::Running,
            WaitReason::None,
            None,
            call("shell", serde_json::json!({})),
            "(app)".into(),
            now,
        );
        assert_eq!(c.look(&target), Look::Working(Some(Doing::RunningCode)));
    }

    #[test]
    fn a_roots_look_is_its_most_urgent_then_latest_agent() {
        let t0 = Instant::now();
        let root = Path::new("/wt");
        let mut c = Conductor::default();
        let tab = |id| AgentTarget::new(root, Some(id));
        let run = |c: &mut Conductor, id, tool: &str, at| {
            c.observe(&tab(id), AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, None, call(tool, serde_json::json!({})), "(app)".into(), at);
        };
        run(&mut c, 1, "Read", t0);
        run(&mut c, 2, "Edit", t0 + Duration::from_secs(1));
        assert_eq!(c.root_look_where(root, |_| true), Look::Working(Some(Doing::Writing)));
        // A filtered-out tab doesn't stand for the root.
        assert_eq!(
            c.root_look_where(root, |t| t.tab_id != Some(2)),
            Look::Working(Some(Doing::Searching))
        );
        // An open question outranks a sibling that reported later but only
        // works: both are "running" to their hooks.
        run(&mut c, 1, "AskUserQuestion", t0 + Duration::from_secs(2));
        run(&mut c, 2, "Edit", t0 + Duration::from_secs(3));
        assert_eq!(c.root_look_where(root, |_| true), Look::Asking);
        // Answered, it works on, then stops for a permission prompt.
        run(&mut c, 1, "Read", t0 + Duration::from_secs(4));
        c.observe(&tab(1), AgentKind::ClaudeCode, AgentState::Waiting, WaitReason::PermissionPrompt, None, None, "(app)".into(), t0);
        assert_eq!(c.root_look_where(root, |_| true), Look::Waiting(WaitReason::PermissionPrompt));
        assert_eq!(c.root_look_where(root, |_| false), Look::Rest);
    }

    #[test]
    fn a_read_made_before_a_new_tool_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.jsonl");
        std::fs::write(&file, "{\"type\":\"user\",\"message\":{\"content\":[]}}\n").unwrap();
        let t0 = Instant::now();
        let target = AgentTarget::new(dir.path(), Some(7));
        let mut c = Conductor::default();
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, Some(file.clone()), None, "(app)".into(), t0);
        let jobs = c.activity_jobs(t0);
        assert_eq!(jobs.len(), 1);
        // The read happens off the UI thread; meanwhile a command starts.
        let reads: Vec<_> = jobs.into_iter().map(read_activity).collect();
        let bash = Some(agent_runtime::ToolCall {
            name: "Bash".into(),
            id: Some("toolu_2".into()),
            input: serde_json::json!({ "command": "make" }),
        });
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, Some(file), bash, "(app)".into(), t0);
        c.apply_activity(reads);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::RunningCode)));
        // Stopped agents take no late reads either.
        let reads: Vec<_> = c.activity_jobs(t0 + ACTIVITY_EVERY).into_iter().map(read_activity).collect();
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Idle, WaitReason::TurnComplete, None, None, "(app)".into(), t0);
        c.apply_activity(reads);
        assert_eq!(c.look(&target), Look::Rest);
        assert_eq!(c.activity_text(&target), None);
    }

    #[test]
    fn a_transcript_that_cannot_be_read_is_tried_again() {
        // A directory stats like a file but can't be read as one.
        let dir = tempfile::tempdir().unwrap();
        let t0 = Instant::now();
        let target = AgentTarget::new(dir.path(), Some(6));
        let mut c = Conductor::default();
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, Some(dir.path().to_path_buf()), None, "(app)".into(), t0);
        c.refresh_activity(t0);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::Thinking)));
        assert!(!c.activity_source.contains_key(&target));

        // A readable one is remembered, so an unchanged one isn't read again.
        let file = dir.path().join("t.jsonl");
        std::fs::write(&file, "").unwrap();
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, Some(file), None, "(app)".into(), t0);
        c.refresh_activity(t0);
        assert!(c.activity_source.contains_key(&target));
    }

    #[test]
    fn refreshing_reads_a_finished_tool_as_thinking() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let t0 = Instant::now();
        let target = AgentTarget::new(dir.path(), Some(5));
        let mut c = Conductor::default();
        let bash = agent_runtime::ToolCall {
            name: "Bash".into(),
            id: Some("toolu_1".into()),
            input: serde_json::json!({ "command": "make" }),
        };
        c.observe(&target, AgentKind::ClaudeCode, AgentState::Running, WaitReason::None, Some(transcript.clone()), Some(bash), "(app)".into(), t0);
        c.refresh_activity(t0);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::RunningCode)));
        std::fs::write(
            &transcript,
            "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\"}]}}\n",
        )
        .unwrap();
        // Throttled: too soon to look again.
        c.refresh_activity(t0 + Duration::from_millis(100));
        assert_eq!(c.look(&target), Look::Working(Some(Doing::RunningCode)));
        c.refresh_activity(t0 + ACTIVITY_EVERY);
        assert_eq!(c.look(&target), Look::Working(Some(Doing::Thinking)));
    }

    #[test]
    fn root_state_where_drops_filtered_tabs() {
        let now = Instant::now();
        let root = Path::new("/worktree");
        let mut conductor = Conductor::default();
        for (id, state) in [(7, AgentState::Waiting), (8, AgentState::Idle)] {
            conductor.observe(
                &AgentTarget::new(root, Some(id)),
                AgentKind::Codex,
                state,
                WaitReason::None,
                None,
                None,
                "(app)".into(),
                now,
            );
        }
        assert_eq!(conductor.root_state(root), AgentState::Waiting);
        assert_eq!(
            conductor.root_state_where(root, |t| t.tab_id != Some(7)),
            AgentState::Idle
        );
        assert_eq!(
            conductor.root_state_where(root, |_| false),
            AgentState::Unknown
        );
    }

    #[test]
    fn legacy_selection_stays_on_the_tab_when_it_is_not_the_only_owner() {
        let now = Instant::now();
        let root = Path::new("/worktree");
        let mut conductor = Conductor::default();
        conductor.observe(
            &AgentTarget::new(root, None),
            AgentKind::ClaudeCode,
            AgentState::Waiting,
            WaitReason::PermissionPrompt,
            None,
            None,
            "(w)".into(),
            now,
        );
        let tab = AgentTarget::new(root, Some(8));
        assert_eq!(
            conductor
                .selection_target(tab.clone(), &AgentKind::ClaudeCode, false)
                .tab_id,
            Some(8)
        );
        assert_eq!(
            conductor
                .selection_target(tab, &AgentKind::ClaudeCode, true)
                .tab_id,
            None
        );
    }

    #[test]
    fn sibling_tabs_count_and_finish_independently() {
        let now = Instant::now();
        let root = Path::new("/worktree");
        let first = AgentTarget::new(root, Some(1));
        let second = AgentTarget::new(root, Some(2));
        let mut conductor = Conductor::default();
        let observe = |conductor: &mut Conductor, target, state, reason| {
            conductor.observe(
                target,
                AgentKind::Codex,
                state,
                reason,
                None,
                None,
                "(app)".into(),
                now,
            )
        };
        for tab in [&first, &second] {
            observe(&mut conductor, tab, AgentState::Running, WaitReason::None);
        }
        let view = conductor.tick(now, Some(&second), |tab, _| tab.tab_id.unwrap().to_string());
        assert_eq!(view.running, 2);
        assert_eq!(
            view.lines
                .iter()
                .map(|line| line.nav.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );

        assert_eq!(
            observe(
                &mut conductor,
                &first,
                AgentState::Idle,
                WaitReason::TurnComplete
            ),
            Some(AgentState::Running)
        );
        assert_eq!(conductor.root_state(root), AgentState::Running);
        assert_eq!(conductor.tick(now, None, |_, _| String::new()).running, 1);
        conductor.stopped(&second);
        assert_eq!(conductor.root_state(root), AgentState::Idle);
        assert_eq!(conductor.tick(now, None, |_, _| String::new()).running, 0);
    }

    #[test]
    fn idle_rests_with_no_caption() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Idle, t0);
        let v = c.tick(t0, None, |_, _| String::new());
        assert!(v.lines.is_empty());
        assert_eq!(v.frame, scene::frame_index(Pose::Rest, true));
    }

    #[test]
    fn the_clock_survives_refreshes_and_resets_after_idle() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Running, t0);
        let again = |c: &mut Conductor, s, at| {
            c.observe(
                &target("/w"),
                AgentKind::Codex,
                s,
                WaitReason::None,
                None,
                None,
                "(app)".into(),
                at,
            )
        };
        again(&mut c, AgentState::Running, t0 + Duration::from_secs(30));
        let v = c.tick(t0 + Duration::from_secs(40), None, |_, _| String::new());
        assert_eq!(v.lines[0].clone().text, "Working for 40s…");
        again(&mut c, AgentState::Idle, t0 + Duration::from_secs(41));
        again(&mut c, AgentState::Running, t0 + Duration::from_secs(50));
        let v = c.tick(t0 + Duration::from_secs(55), None, |_, _| String::new());
        assert_eq!(v.lines[0].clone().text, "Working for 5s…");
    }

    #[test]
    fn a_waiting_agent_gets_the_cue_pose() {
        let t0 = Instant::now();
        let mut c = Conductor::default();
        c.observe(
            &target("/w"),
            AgentKind::ClaudeCode,
            AgentState::Waiting,
            WaitReason::PermissionPrompt,
            None,
            None,
            "(app)".into(),
            t0,
        );
        let v = c.tick(t0, None, |_, _| String::new());
        assert_eq!(v.lines[0].clone().text, "Needs your OK");
        assert_eq!(v.frame, scene::frame_index(Pose::Cue, true));
    }

    #[test]
    fn up_to_three_agents_stack_selected_first_then_more() {
        let t0 = Instant::now();
        let mut c = Conductor::default();
        for (root, label) in [
            ("/a", "(a)"),
            ("/b", "(b)"),
            ("/c", "(c)"),
            ("/d", "(d)"),
            ("/e", "(e)"),
        ] {
            c.observe(
                &target(root),
                AgentKind::Codex,
                AgentState::Running,
                WaitReason::None,
                None,
                None,
                label.into(),
                t0,
            );
        }
        c.observe(
            &target("/d"),
            AgentKind::Codex,
            AgentState::Waiting,
            WaitReason::PermissionPrompt,
            None,
            None,
            "(d)".into(),
            t0,
        );
        let v = c.tick(t0, Some(&target("/c")), |p, _| p.root.display().to_string());
        let labels: Vec<&str> = v.lines.iter().map(|l| l.label.as_str()).collect();
        // Selected, then waiting on you, then running by path.
        assert_eq!(labels, ["(c)", "(d)", "(a)"]);
        assert_eq!(v.more, 2);
        assert_eq!(v.lines[1].text, "Needs your OK");
        assert_eq!(v.lines[0].nav, "/c", "each line navigates to its own agent");
    }

    #[test]
    fn he_keeps_the_beat_and_cues_while_one_waits() {
        let t0 = Instant::now();
        let mut c = conductor_with("/a", AgentState::Running, t0);
        let v = c.tick(t0, None, |_, _| String::new());
        assert!(v.frame < CONDUCT_FRAMES * 2, "conducts while anyone plays");

        c.observe(
            &target("/b"),
            AgentKind::Codex,
            AgentState::Waiting,
            WaitReason::None,
            None,
            None,
            "(b)".into(),
            t0,
        );
        let v = c.tick(t0, None, |_, _| String::new());
        let cueing = |f| {
            (0..CONDUCT_FRAMES).any(|b| {
                [true, false]
                    .iter()
                    .any(|&e| scene::frame_index(Pose::ConductCue(b), e) == f)
            })
        };
        assert!(cueing(v.frame), "still beating, free hand raised");

        // Only the waiting one left: baton up and still.
        c.stopped(&target("/a"));
        let v = c.tick(t0, None, |_, _| String::new());
        assert!(
            v.frame == scene::frame_index(Pose::Cue, true)
                || v.frame == scene::frame_index(Pose::Cue, false)
        );
        assert_eq!(v.lines.len(), 1, "a stopped agent leaves the bubble");
    }

    #[test]
    fn an_announcement_takes_its_agents_line() {
        let t0 = Instant::now();
        let mut c = conductor_with("/a", AgentState::Running, t0);
        c.observe(
            &target("/b"),
            AgentKind::Codex,
            AgentState::Idle,
            WaitReason::TurnComplete,
            None,
            None,
            "(b)".into(),
            t0,
        );
        c.announce(
            &target("/b"),
            "(b)".into(),
            "Codex finished. Your turn".into(),
            String::new(),
            true,
            t0,
        );
        let v = c.tick(t0, None, |_, _| String::new());
        let texts: Vec<(&str, bool)> = v
            .lines
            .iter()
            .map(|l| (l.label.as_str(), l.announcement))
            .collect();
        assert_eq!(texts, [("(b)", true), ("(app)", false)]);
        // Starting work again retires the stale "finished".
        c.observe(
            &target("/b"),
            AgentKind::Codex,
            AgentState::Running,
            WaitReason::None,
            None,
            None,
            "(b)".into(),
            t0,
        );
        let v = c.tick(t0, None, |_, _| String::new());
        assert!(v.lines.iter().all(|l| !l.announcement));
        assert_eq!(v.lines.len(), 2);
    }

    fn wait_on(c: &mut Conductor, root: &str, state: AgentState, at: Instant) {
        c.observe(
            &target(root),
            AgentKind::ClaudeCode,
            state,
            WaitReason::PermissionPrompt,
            None,
            None,
            "(w)".into(),
            at,
        );
    }

    #[test]
    fn going_to_a_waiting_agent_dismisses_it_until_it_waits_again() {
        let t0 = Instant::now();
        let mut c = Conductor::default();
        wait_on(&mut c, "/w", AgentState::Waiting, t0);
        let v = c.tick(t0, Some(&target("/other")), |_, _| String::new());
        assert_eq!(v.lines[0].text, "Needs your OK");

        // You go and look: the line goes, and so does his cue.
        let v = c.tick(t0, Some(&target("/w")), |_, _| String::new());
        assert!(v.lines.is_empty());
        assert!(
            v.frame == scene::frame_index(Pose::Rest, true)
                || v.frame == scene::frame_index(Pose::Rest, false)
        );

        // The same wait refreshing stays dismissed, even after you leave.
        wait_on(&mut c, "/w", AgentState::Waiting, t0);
        let v = c.tick(t0, Some(&target("/other")), |_, _| String::new());
        assert!(v.lines.is_empty());

        // A new wait after it moves on comes back.
        wait_on(&mut c, "/w", AgentState::Running, t0);
        wait_on(&mut c, "/w", AgentState::Waiting, t0);
        let v = c.tick(t0, Some(&target("/other")), |_, _| String::new());
        assert_eq!(v.lines[0].text, "Needs your OK");
    }

    #[test]
    fn a_wait_that_starts_while_you_are_there_still_shows() {
        let t0 = Instant::now();
        let mut c = Conductor::default();
        wait_on(&mut c, "/w", AgentState::Running, t0);
        c.tick(t0, Some(&target("/w")), |_, _| String::new());
        wait_on(&mut c, "/w", AgentState::Waiting, t0);
        let v = c.tick(t0, Some(&target("/w")), |_, _| String::new());
        assert_eq!(v.lines[0].text, "Needs your OK");
        // Clicking it (dismiss) clears it in place.
        c.dismiss(&target("/w"));
        let v = c.tick(t0, Some(&target("/w")), |_, _| String::new());
        assert!(v.lines.is_empty());
    }

    #[test]
    fn going_to_a_finished_agent_retires_its_announcement() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Idle, t0);
        c.announce(
            &target("/w"),
            "(app)".into(),
            "Codex finished. Your turn".into(),
            String::new(),
            true,
            t0,
        );
        let v = c.tick(t0, Some(&target("/other")), |_, _| String::new());
        assert_eq!(v.lines.len(), 1);
        let v = c.tick(t0, Some(&target("/w")), |_, _| String::new());
        assert!(v.lines.is_empty());
    }

    #[test]
    fn only_waits_and_announcements_need_you() {
        let t0 = Instant::now();
        let mut c = conductor_with("/run", AgentState::Running, t0);
        assert!(
            !c.tick(t0, None, |_, _| String::new()).needs_you(),
            "progress alone is not urgent"
        );
        wait_on(&mut c, "/w", AgentState::Waiting, t0);
        assert!(c.tick(t0, None, |_, _| String::new()).needs_you());
        c.dismiss(&target("/w"));
        assert!(
            !c.tick(t0, None, |_, _| String::new()).needs_you(),
            "a seen wait no longer is"
        );
        c.announce(
            &target("/run"),
            "(app)".into(),
            "finished".into(),
            String::new(),
            true,
            t0,
        );
        assert!(c.tick(t0, None, |_, _| String::new()).needs_you());
    }

    #[test]
    fn a_finish_bows_then_rests() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Idle, t0);
        c.announce(
            &target("/w"),
            "(app)".into(),
            "Codex finished. Your turn".into(),
            String::new(),
            true,
            t0,
        );
        let v = c.tick(t0, None, |_, _| String::new());
        assert_eq!(v.frame, scene::frame_index(Pose::Bow(0), false));
        assert_eq!(v.lines[0].clone().text, "Codex finished. Your turn");
        let v = c.tick(t0 + BOW_FRAME * (BOW_FRAMES as u32 + 1), None, |_, _| {
            String::new()
        });
        assert!(
            matches!(v.frame, f if f == scene::frame_index(Pose::Rest, true) || f == scene::frame_index(Pose::Rest, false))
        );
        let v = c.tick(t0 + ANNOUNCE_FOR, None, |_, _| String::new());
        assert!(v.lines.is_empty());
    }

    #[test]
    fn he_blinks() {
        let t0 = Instant::now();
        let mut c = conductor_with("/w", AgentState::Idle, t0);
        let mut closed = 0;
        for i in 0..200 {
            let v = c.tick(t0 + Duration::from_millis(i * 50), None, |_, _| {
                String::new()
            });
            if v.frame == scene::frame_index(Pose::Rest, false) {
                closed += 1;
            }
        }
        assert!(closed > 0, "eyes close at least once in 10 s");
        assert!(closed < 40, "but are mostly open ({closed}/200)");
    }
}
