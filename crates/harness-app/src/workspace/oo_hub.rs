//! The app side of `oo`: hosts the one [`::oo_hub::Hub`] per app process,
//! gives each task agent its identity at launch, and types the hub's
//! messages into agent tabs.
//!
//! Threads: the hub calls [`HarnessHost`] from its own HTTP threads and from
//! wherever `tick`/`flush_queued`/`revoke_task` run (always a background
//! thread here). The host never touches GPUI: it reads a snapshot the UI
//! thread refreshes (a reader holds the lock only to copy out), types into
//! tmux itself, and hands spawn requests to the UI through a channel.
//!
//! Who is an `oo` agent: an agent tab launched in a task's member folder,
//! its coordinator pane, or a project's plain worktree, not a factory
//! stage, which got a token at launch. A plain worktree is its own
//! one-member scope, hub task id `worktree:<registry id>`
//! ([`crate::workspace::plain_scope`]). A tab with no live token (a factory
//! stage, an agent from before `oo`, a main checkout) is not listed and gets
//! nothing typed into it.

use super::*;

use super::state::FirstTurn;

use crate::panes_state::HelperMark;
use ::oo_hub::{
    AgentInfo, Delivery, Hub, HubHandle, HubHost, Identity, Role, SpawnAnswer, SpawnRequest,
    Target, TaskInfo, TaskMember,
};
use std::ffi::OsStr;
use std::sync::{Mutex, RwLock};

/// What `oo` says (via the hub) where nothing can type into an agent.
pub(crate) const NEEDS_TMUX: &str = "Agent collaboration needs tmux";

/// The hub's folder for this app: `<data_dir>/oo-hub/<dev|release>`. The Dev
/// and the installed app share `~/.openorchestra` (and one tmux server), so
/// each keeps its own tokens, requests and `hub.json`; an agent's
/// `HARNESS_OO_DIR` names its own app's folder. Stable across restarts,
/// since running agents keep it in their environment.
pub(crate) fn hub_dir(data_dir: &Path) -> PathBuf {
    let flavour = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    data_dir.join("oo-hub").join(flavour)
}

/// The sidebar's connector-line rows for one task's requests
/// ([`::oo_hub::Hub::requests_in`]): those its own agents sent each other,
/// as `(request id, target worktree, state)` in the states the lines know —
/// open ones are `working`, an answer is `completed`, and one that went
/// unanswered (idle, expired, denied) is `failed`.
pub(crate) fn oo_link_rows(
    requests: &[::oo_hub::Request],
) -> Vec<crate::workspace::ui::sidebar::links::A2aRow> {
    use ::oo_hub::RequestState as S;
    requests
        .iter()
        .filter(|r| r.from.task_id == r.task_id)
        .map(|r| {
            let state = match r.state {
                S::Pending | S::Queued | S::AwaitingApproval => "working",
                S::Answered => "completed",
                S::IdleNoReply | S::Denied | S::Expired => "failed",
            };
            (r.id.clone(), r.worktree_id.clone(), state.to_string())
        })
        .collect()
}

/// An agent started on this first turn gets no `oo` identity: a factory
/// stage (the factory drives it) or a Review Overview follow-up chat (it
/// discusses a report with the user; it is not one of the task's agents).
pub(crate) fn first_turn_excludes_oo(first: Option<&FirstTurn>) -> bool {
    matches!(first, Some(FirstTurn::Stage { .. } | FirstTurn::Review(_)))
}

/// Environment variables as `(name, value)`.
pub(crate) type EnvPairs = Vec<(String, String)>;

/// Where an agent's `oo` env goes: `(tmux session env, command env)`. With
/// a tmux session the session carries it (its shell inherits it); without
/// one (Mac/Linux with no tmux) it rides on the agent's own command line,
/// so `oo` still reaches the hub and is told that delivery needs tmux.
pub(crate) fn place_oo_env(has_session: bool, env: EnvPairs) -> (EnvPairs, EnvPairs) {
    if has_session {
        env.into_iter().partition(|(name, _)| name != "HARNESS_OO_TOKEN_FILE")
    } else {
        (Vec::new(), env)
    }
}

/// The launch environment that gives an agent its `oo` identity: the hub's
/// folder, its token, and `exe_dir` (where `oo` ships, beside the app) put
/// first on `path`, with `HARNESS_OO_BIN` naming `oo` there by absolute path
/// for a login shell that rebuilds PATH without it.
pub(crate) fn oo_env(
    dir: &Path,
    token_file: &Path,
    exe_dir: Option<&Path>,
    path: Option<&OsStr>,
) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "HARNESS_OO_DIR".to_string(),
            dir.to_string_lossy().into_owned(),
        ),
        ("HARNESS_OO_TOKEN_FILE".to_string(), token_file.to_string_lossy().into_owned()),
    ];
    if let Some(exe_dir) = exe_dir {
        env.push((
            "HARNESS_OO_BIN".to_string(),
            exe_dir
                .join(format!("oo{}", std::env::consts::EXE_SUFFIX))
                .to_string_lossy()
                .into_owned(),
        ));
        let rest = path
            .map(|p| std::env::split_paths(p).collect::<Vec<_>>())
            .unwrap_or_default();
        let parts =
            std::iter::once(exe_dir.to_path_buf()).chain(rest.into_iter().filter(|p| p != exe_dir));
        match std::env::join_paths(parts) {
            Ok(joined) => env.push(("PATH".to_string(), joined.to_string_lossy().into_owned())),
            Err(e) => log::warn!("oo: could not put {} on PATH: {e}", exe_dir.display()),
        }
    }
    env
}

/// The folder `oo` ships in: the app binary's.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// A member pane's agent tabs `(id, live)`, best first: live ones before
/// dead ones; among each, the active tab, then the rest newest first (tab
/// ids only grow). A repo's name routes to the first when it is live.
pub(crate) fn route_order(agent_tabs: &[(u64, bool)], active: Option<u64>) -> Vec<u64> {
    let rank = |live: bool| {
        let mut ids: Vec<u64> = agent_tabs
            .iter()
            .filter(|(_, l)| *l == live)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        if let Some(pos) = active.and_then(|a| ids.iter().position(|id| *id == a)) {
            let a = ids.remove(pos);
            ids.insert(0, a);
        }
        ids
    };
    rank(true).into_iter().chain(rank(false)).collect()
}

/// How long after an agent tab opens the sweep leaves it alone: the open
/// path waits (up to [`READY_WAIT`]) for its CLI to come up and settle,
/// and types its queued asks itself.
pub(crate) const FRESH_WINDOW: Duration = Duration::from_secs(40);

/// The sweep's routes without tabs opened less than [`FRESH_WINDOW`] ago
/// (`opened`: hub tab id to when it opened in this app run). A folder left
/// with no tab is dropped.
pub(crate) fn settled_routes(
    routes: &[(String, String, Vec<String>)],
    opened: &HashMap<String, std::time::Instant>,
    now: std::time::Instant,
) -> Vec<(String, String, Vec<String>)> {
    routes
        .iter()
        .map(|(task, worktree, tabs)| {
            let tabs: Vec<String> = tabs
                .iter()
                .filter(|t| {
                    opened
                        .get(*t)
                        .is_none_or(|at| now.saturating_duration_since(*at) >= FRESH_WINDOW)
                })
                .cloned()
                .collect();
            (task.clone(), worktree.clone(), tabs)
        })
        .filter(|(_, _, tabs)| !tabs.is_empty())
        .collect()
}

/// The longest the open path waits for a new agent's CLI to take the
/// terminal's foreground, and how long it then lets it settle (draw its
/// input box) before typing, as the coordinator's restart nudge does.
const READY_WAIT: Duration = Duration::from_secs(30);
const READY_SETTLE: Duration = Duration::from_millis(3500);

/// A pane's foreground command is the agent, not a shell.
pub(crate) fn foreground_is_agent(command: &str) -> bool {
    crate::tmux::foreground_is_agent(command)
}

/// Wait (blocking) until `session`'s foreground is no longer a shell, then
/// [`READY_SETTLE`]. False when the agent never came up within
/// [`READY_WAIT`].
fn wait_until_agent_ready(session: &str) -> bool {
    let deadline = std::time::Instant::now() + READY_WAIT;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        let up = crate::tmux::foreground_command(session).is_some_and(|c| foreground_is_agent(&c));
        if up {
            std::thread::sleep(READY_SETTLE);
            return true;
        }
    }
    false
}

/// What became of a helper's opening prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelperPrompt {
    Typed,
    /// Its CLI never came up or has exited: nothing typed.
    Exited,
    /// Not typed for another reason (tmux didn't answer, its prompt was
    /// never answered).
    NotTyped,
}

/// Longest a helper's opening prompt waits for a prompt the helper shows
/// (a permission dialog) to be answered.
const HELPER_PROMPT_HOLD: Duration = Duration::from_secs(30 * 60);

/// Type a helper's opening prompt: once its CLI is up (`ready`), after any
/// prompt it shows is answered (`waiting`, asked every `poll`), and only
/// while its CLI still leads the pane (`type_it` checks that right before
/// typing).
pub(crate) fn helper_prompt_outcome(
    ready: impl FnOnce() -> bool,
    waiting: impl Fn() -> bool,
    poll: Duration,
    type_it: impl FnOnce() -> crate::tmux::AgentTyping,
) -> HelperPrompt {
    use crate::tmux::AgentTyping as A;
    if !ready() {
        return HelperPrompt::Exited;
    }
    let deadline = std::time::Instant::now() + HELPER_PROMPT_HOLD;
    while waiting() {
        if std::time::Instant::now() >= deadline {
            return HelperPrompt::NotTyped;
        }
        std::thread::sleep(poll);
    }
    match type_it() {
        A::Sent => HelperPrompt::Typed,
        A::NotAgent => HelperPrompt::Exited,
        A::Unknown | A::Failed => HelperPrompt::NotTyped,
    }
}

/// End the request of the helper in `hub_tab`, whose CLI exited before its
/// prompt was typed. Its request may not name the tab yet (the hub learns
/// it once the open settles): a few tries, a second apart.
fn report_helper_exited(hub: &::oo_hub::Hub, hub_tab: &str) {
    for _ in 0..30 {
        if hub.helper_exited(hub_tab) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    log::warn!("oo: no open helper request for {hub_tab}; left as it is");
}

/// Sessions whose agent is running, from one `tmux list-panes` (the same
/// evidence as [`crate::tmux::missing_agent_keys`]).
pub(crate) fn live_agent_sessions(
    panes: &[crate::tmux::PaneInfo],
) -> std::collections::HashSet<String> {
    panes
        .iter()
        .filter(|p| p.agent_session && (!crate::tmux::is_shell(&p.current) || p.launch_running))
        .map(|p| p.session.clone())
        .collect()
}

/// The app tab id in a `harness_<slug>_<id>` session name.
pub(crate) fn session_tab_id(session: &str) -> Option<u64> {
    let rest = session.strip_prefix("harness_")?;
    let (_, id) = rest.rsplit_once('_')?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    id.parse().ok()
}

/// App tab ids whose tokens survive a restart: every agent tab open now,
/// and every tab with a live `harness_*` tmux session (tab ids are global,
/// so the name alone says which; `panes.json` isn't trusted, since another
/// app build may have rewritten it).
pub(crate) fn tabs_to_keep(live_sessions: &[String], open_now: &[u64]) -> Vec<u64> {
    let mut keep: Vec<u64> = open_now.to_vec();
    for id in live_sessions.iter().filter_map(|s| session_tab_id(s)) {
        if !keep.contains(&id) {
            keep.push(id);
        }
    }
    keep
}

// ------------------------------------------------------------------ snapshot

/// A helper tab (Task 4 fills these in): its label and its caller's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HelperFacts {
    pub label: String,
    pub of_name: String,
}

/// How an allowed helper launches: its opening prompt, whether it rides
/// the command line (`-- <prompt>`) or is typed in once the agent is up,
/// its tab's mark, and the `oo` env minted for it (`Role::Helper`).
pub(crate) struct HelperLaunch {
    pub prompt: String,
    pub inline: bool,
    pub mark: HelperMark,
    pub env: EnvPairs,
}

/// Every helper tab on record, by app tab id (ids are global).
pub(crate) fn helpers_in(state: &crate::panes_state::PanesState) -> HashMap<u64, HelperMark> {
    state
        .worktrees
        .values()
        .flat_map(|w| w.helpers.iter().map(|(id, m)| (*id, m.clone())))
        .collect()
}

/// The helper marks a pane saves: of its tabs `ids`, those marked now
/// (`marked`) or on its record (`recorded`).
pub(crate) fn pane_helpers(
    ids: &[u64],
    marked: &HashMap<u64, HelperMark>,
    recorded: Option<&std::collections::BTreeMap<u64, HelperMark>>,
) -> std::collections::BTreeMap<u64, HelperMark> {
    ids.iter()
        .filter_map(|id| {
            marked
                .get(id)
                .or_else(|| recorded.and_then(|r| r.get(id)))
                .map(|m| (*id, m.clone()))
        })
        .collect()
}

/// A helper tab's title: its label, which the hub defaults to
/// `<kind> helper` when the caller gave none.
pub(crate) fn helper_tab_title(label: &str, kind: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        format!("{kind} helper")
    } else {
        label.to_string()
    }
}

/// The agent a pane records as its own (`tabs`: `(id, agent kind)`): its
/// first agent tab that isn't a helper, else what the record had. A helper
/// never becomes it, so closing one never leaves STOPPED with a Restart for
/// the helper's kind.
pub(crate) fn agent_of_record(
    tabs: &[(u64, Option<AgentKind>)],
    helpers: &HashMap<u64, HelperMark>,
    recorded: Option<AgentKind>,
) -> Option<AgentKind> {
    tabs.iter()
        .filter(|(id, _)| !helpers.contains_key(id))
        .find_map(|(_, a)| a.clone())
        .or(recorded)
}

/// tmux's panes without helper tabs' sessions: a running helper must not
/// count as its pane's agent (it would hide a dead main agent).
pub(crate) fn without_helper_sessions(
    panes: Vec<crate::tmux::PaneInfo>,
    helpers: &HashMap<u64, HelperMark>,
) -> Vec<crate::tmux::PaneInfo> {
    panes
        .into_iter()
        .filter(|p| session_tab_id(&p.session).is_none_or(|id| !helpers.contains_key(&id)))
        .collect()
}

/// The tooltip on a helper's tab.
pub(crate) fn helper_tab_tooltip(mark: &HelperMark) -> String {
    format!("helper of {}", mark.of_name)
}

/// Most bytes a helper's prompt may take, shell-quoted, on the launch line
/// (or typed in as one line); a longer one is saved to a file it is
/// pointed at.
const MAX_INLINE_PROMPT: usize = 4096;

/// The first turn a helper gets: its prompt, or for one too long to pass
/// whole, a pointer to `file` holding it (the caller writes it).
pub(crate) fn helper_turn(prompt: &str, file: &Path) -> (String, bool) {
    if crate::tmux::launch_quoted_len(prompt) <= MAX_INLINE_PROMPT {
        return (prompt.to_string(), false);
    }
    (
        format!(
            "You are a helper agent. Your instructions and the request are in {}: read that file and follow it.",
            crate::platform::OS.shell_path(file)
        ),
        true,
    )
}

/// One agent tab of a task pane, as the UI thread sees it.
#[derive(Clone, Debug)]
pub(crate) struct TabFacts {
    pub id: u64,
    /// The tab's id in the hub (its token's `tab_id`).
    pub hub_tab: String,
    pub kind: String,
    pub state: Option<AgentState>,
    pub helper: Option<HelperFacts>,
    /// Its agent is running, or nothing says otherwise (no listing yet, no
    /// tmux). A tab whose agent exited stays an agent tab, as a shell.
    pub live: bool,
}

/// One task pane (a member folder or the coordinator) and its agent tabs.
#[derive(Clone, Debug)]
pub(crate) struct PaneFacts {
    pub task_id: String,
    pub worktree_id: String,
    /// The member's repo; empty for the coordinator.
    pub repo: String,
    /// The agents' cwd: the member's worktree, or the coordinator folder.
    pub root: PathBuf,
    pub key: String,
    pub active: Option<u64>,
    /// The pane's agent is known to have stopped (STOPPED pill).
    pub stopped: bool,
    pub tabs: Vec<TabFacts>,
}

/// Where the hub can type for one of its tab ids.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OoTab {
    pub task_id: String,
    pub worktree_id: String,
    pub key: String,
    pub tab: u64,
    pub root: PathBuf,
    pub name: String,
    /// Holds its member folder's repo name: asks to the repo come here, and
    /// if its agent turns out gone they queue for the next agent there.
    pub repo_named: bool,
    /// Idle, or its agent is gone.
    pub idle: bool,
    /// Its agent is running and shows a prompt (a permission dialog):
    /// lines for it are held until the prompt is answered.
    pub waiting: bool,
}

/// Everything the hub's threads may read, refreshed by the UI thread.
#[derive(Clone, Debug, Default)]
pub(crate) struct OoSnapshot {
    pub has_tmux: bool,
    pub tasks: Vec<TaskInfo>,
    pub agents: HashMap<String, Vec<AgentInfo>>,
    pub tabs: HashMap<String, OoTab>,
    pub live_helpers: HashMap<String, usize>,
    /// `(task_id, worktree_id, hub tabs)`: each member folder's live agents
    /// in [`route_order`], where its queued asks go (the first that takes
    /// them).
    pub routes: Vec<(String, String, Vec<String>)>,
}

/// Build the hub's view from the panes' facts. Only tabs with a live token
/// (`has_token`) count. Names are unique within a task: a member's best
/// live agent ([`route_order`]) takes the repo name (the coordinator's,
/// `coordinator`), any other agent there `<repo>-<tab id>`, a helper its
/// label; a name already taken gets `-<tab id>` too. A member with no live
/// agent leaves its repo name free, so asks to it queue for the folder. A
/// STOPPED pane's tabs count as dead.
pub(crate) fn build_snapshot(
    has_tmux: bool,
    tasks: Vec<TaskInfo>,
    panes: &[PaneFacts],
    has_token: &dyn Fn(&str) -> bool,
) -> OoSnapshot {
    let mut snap = OoSnapshot {
        has_tmux,
        tasks,
        ..OoSnapshot::default()
    };
    let mut taken: HashMap<String, Vec<String>> = HashMap::new();
    for pane in panes {
        let tabs: Vec<&TabFacts> = pane.tabs.iter().filter(|t| has_token(&t.hub_tab)).collect();
        if tabs.is_empty() {
            continue;
        }
        let live = |t: &TabFacts| t.live && !pane.stopped;
        let coordinator = pane.worktree_id == a2a_broker::COORDINATOR_TENANT;
        let own: Vec<(u64, bool)> = tabs
            .iter()
            .filter(|t| t.helper.is_none())
            .map(|t| (t.id, live(t)))
            .collect();
        let order = route_order(&own, pane.active);
        let base = if coordinator {
            "coordinator".to_string()
        } else {
            pane.repo.clone()
        };
        let names = taken.entry(pane.task_id.clone()).or_default();
        let mut add = |t: &TabFacts, wanted: String, repo_named: bool, snap: &mut OoSnapshot| {
            let name = if names.iter().any(|n| n.eq_ignore_ascii_case(&wanted)) {
                format!("{wanted}-{}", t.id)
            } else {
                wanted
            };
            names.push(name.clone());
            // A helper runs on its own: a pane shown STOPPED for its main
            // agent doesn't stop it.
            let alive = if t.helper.is_some() { t.live } else { live(t) };
            let idle = !alive || t.state == Some(AgentState::Idle);
            let busy = alive && matches!(t.state, Some(AgentState::Running | AgentState::Waiting));
            let waiting = alive && t.state == Some(AgentState::Waiting);
            snap.agents
                .entry(pane.task_id.clone())
                .or_default()
                .push(AgentInfo {
                    name: name.clone(),
                    kind: t.kind.clone(),
                    repo: pane.repo.clone(),
                    tab_id: t.hub_tab.clone(),
                    worktree_id: pane.worktree_id.clone(),
                    busy,
                    helper_of: t.helper.as_ref().map(|h| h.of_name.clone()),
                });
            snap.tabs.insert(
                t.hub_tab.clone(),
                OoTab {
                    task_id: pane.task_id.clone(),
                    worktree_id: pane.worktree_id.clone(),
                    key: pane.key.clone(),
                    tab: t.id,
                    root: pane.root.clone(),
                    name,
                    repo_named,
                    idle,
                    waiting,
                },
            );
        };
        let mut routes = Vec::new();
        for (i, id) in order.iter().enumerate() {
            let Some(t) = tabs.iter().find(|t| t.id == *id) else {
                continue;
            };
            let named = i == 0 && live(t);
            let wanted = if named {
                base.clone()
            } else {
                format!("{base}-{id}")
            };
            add(t, wanted, named && !coordinator, &mut snap);
            if live(t) {
                routes.push(t.hub_tab.clone());
            }
        }
        for t in tabs.iter().filter(|t| t.helper.is_some()) {
            let label = t
                .helper
                .as_ref()
                .map(|h| h.label.clone())
                .unwrap_or_default();
            add(t, label, false, &mut snap);
            // Only a running helper holds a slot (one just opened is live
            // through `opened`). Not `live(t)`: a pane shown STOPPED for its
            // main agent can still run its helpers.
            if t.live {
                *snap.live_helpers.entry(pane.task_id.clone()).or_default() += 1;
            }
        }
        if !coordinator && !routes.is_empty() {
            snap.routes
                .push((pane.task_id.clone(), pane.worktree_id.clone(), routes));
        }
    }
    snap
}

// ------------------------------------------------------------------ delivery

/// What typing a line into an agent tab came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    Sent,
    /// The tab's agent is gone (the tab may be a bare shell): not typed.
    NotRunning,
    /// No evidence either way: not typed.
    NoEvidence,
    /// The agent is running but the keys were not taken.
    Failed,
}

/// Checks the tab's agent and types one line into it. Blocking.
pub(crate) type Typer = Arc<dyn Fn(&OoTab, &str) -> Typed + Send + Sync>;

/// What typing into a pane only while its agent leads it came to.
pub(crate) fn typed_from(typing: crate::tmux::AgentTyping) -> Typed {
    use crate::tmux::AgentTyping as A;
    match typing {
        A::Sent => Typed::Sent,
        // A shell is in the foreground: the agent has exited.
        A::NotAgent => Typed::NotRunning,
        A::Unknown => Typed::NoEvidence,
        A::Failed => Typed::Failed,
    }
}

/// tmux (or `oo-session`): type only into an agent seen running now, never
/// into a shell, which would run another agent's text as a command. The
/// pane's foreground is checked again right before the text goes in.
fn tmux_typer() -> Typer {
    Arc::new(|tab: &OoTab, line: &str| {
        let target = crate::conductor::AgentTarget::new(&tab.root, Some(tab.tab));
        match super::state::tmux_agent_alive(&target, &tab.key) {
            Some(true) => {
                let session = crate::tmux::session_name(&tab.key, tab.tab);
                typed_from(crate::tmux::send_keys_to_agent(&session, line))
            }
            Some(false) => Typed::NotRunning,
            None => Typed::NoEvidence,
        }
    })
}

/// Deliver `line` to `to` (`tab`: the snapshot's entry for `to.tab_id`).
/// No tmux: unavailable. No tab named (a repo with no live agent): queued,
/// the hub flushes it when an agent opens there. The agent holding a repo
/// name turns out gone: queued the same way. Any other agent that is gone
/// (asked by its own `<repo>-<id>` name, a helper, the coordinator): fails
/// at once. Never types into a tab other than the one named, since only
/// that tab may answer. An agent showing a prompt gets nothing typed: the
/// line is held (the hub tries again on its tick), so it can't be taken
/// as an answer to the prompt.
pub(crate) fn deliver_to(
    has_tmux: bool,
    to: &Target,
    tab: Option<&OoTab>,
    line: &str,
    typer: &dyn Fn(&OoTab, &str) -> Typed,
) -> Delivery {
    if !has_tmux {
        return Delivery::Unavailable(NEEDS_TMUX.to_string());
    }
    if to.tab_id.is_none() {
        return Delivery::Queued;
    }
    let Some(tab) = tab.filter(|t| t.task_id == to.task_id) else {
        return Delivery::Unavailable("that agent's tab is closed".to_string());
    };
    if tab.waiting {
        return Delivery::Held;
    }
    match typer(tab, line) {
        Typed::Sent => Delivery::Delivered,
        Typed::NotRunning if tab.repo_named => Delivery::Queued,
        Typed::NotRunning => Delivery::Unavailable(format!("{} is not running", tab.name)),
        Typed::NoEvidence => {
            Delivery::Unavailable(format!("could not tell whether {} is running", tab.name))
        }
        Typed::Failed => Delivery::Unavailable(format!("could not type into {}", tab.name)),
    }
}

// ------------------------------------------------------------------ host

/// A helper the hub asks the UI thread to open, and where the UI says how
/// it went.
pub(crate) struct HelperOpen {
    pub req: SpawnRequest,
    pub hub_tab: String,
    pub done: crossbeam_channel::Sender<Result<(), String>>,
}

/// How long `open_helper` waits for the UI thread to open the tab and its
/// launch to settle (the CLI is looked up off the UI thread, which may run
/// a login shell). The UI thread never waits on the hub (it answers cards
/// and ticks in the background), so this only bounds a slow or closing app.
const HELPER_OPEN_WAIT: Duration = Duration::from_secs(45);

/// The app's [`HubHost`]. Holds no GPUI handle: everything it answers comes
/// from the snapshot the UI thread writes.
pub(crate) struct HarnessHost {
    snapshot: RwLock<OoSnapshot>,
    typer: Typer,
    /// One line at a time: `send_keys` types, waits, then presses Enter,
    /// so two hub threads could otherwise interleave in one input box.
    typing: Mutex<()>,
    spawns: crossbeam_channel::Sender<SpawnRequest>,
    /// Helpers to open, drained by a UI task (`oo_start`).
    helpers: futures::channel::mpsc::UnboundedSender<HelperOpen>,
    helper_wait: Duration,
}

impl HarnessHost {
    pub(crate) fn new(
        typer: Typer,
        spawns: crossbeam_channel::Sender<SpawnRequest>,
        helpers: futures::channel::mpsc::UnboundedSender<HelperOpen>,
    ) -> Self {
        HarnessHost {
            snapshot: RwLock::new(OoSnapshot::default()),
            typer,
            typing: Mutex::new(()),
            spawns,
            helpers,
            helper_wait: HELPER_OPEN_WAIT,
        }
    }

    pub(crate) fn set_snapshot(&self, snap: OoSnapshot) {
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = snap;
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, OoSnapshot> {
        self.snapshot.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the agent of hub tab `hub_tab` shows a prompt now, as the
    /// last snapshot saw it.
    pub(crate) fn tab_waiting(&self, hub_tab: &str) -> bool {
        self.read().tabs.get(hub_tab).is_some_and(|t| t.waiting)
    }
}

impl HubHost for HarnessHost {
    fn agents(&self, task_id: &str) -> Vec<AgentInfo> {
        self.read().agents.get(task_id).cloned().unwrap_or_default()
    }

    fn tasks(&self) -> Vec<TaskInfo> {
        self.read().tasks.clone()
    }

    fn deliver(&self, to: &Target, line: &str) -> Delivery {
        // Copied out: the UI thread's refresh must never wait on typing.
        let (has_tmux, tab) = {
            let snap = self.read();
            let tab = to.tab_id.as_ref().and_then(|t| snap.tabs.get(t)).cloned();
            (snap.has_tmux, tab)
        };
        deliver_to(has_tmux, to, tab.as_ref(), line, &|tab, line| {
            let _one = self.typing.lock().unwrap_or_else(|e| e.into_inner());
            (self.typer)(tab, line)
        })
    }

    fn request_spawn(&self, req: &SpawnRequest) {
        // The UI loop shows the card; the user's answer goes back through
        // `Hub::answer_spawn`, off the UI thread.
        let _ = self.spawns.send(req.clone());
    }

    /// Runs on a hub thread (holding the hub's spawn lock). The tab is
    /// opened on the UI thread: the request goes over a channel a UI task
    /// awaits, and this thread waits for its answer, at most
    /// [`HELPER_OPEN_WAIT`]. No deadlock: the UI thread never waits on the
    /// hub (cards are answered and the clock ticks in the background), and
    /// nothing it calls on the hub takes the spawn lock.
    fn open_helper(&self, req: &SpawnRequest, helper_tab_id: &str) -> Result<(), String> {
        if !self.read().has_tmux {
            return Err(NEEDS_TMUX.to_string());
        }
        // A rendezvous: the UI's `try_send` lands only while this thread
        // waits, so a late answer fails and the UI closes its tab.
        let (done, answer) = crossbeam_channel::bounded(0);
        self.helpers
            .unbounded_send(HelperOpen {
                req: req.clone(),
                hub_tab: helper_tab_id.to_string(),
                done,
            })
            .map_err(|_| "the app is closing".to_string())?;
        match answer.recv_timeout(self.helper_wait) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                return Err("the app did not open it in time".to_string());
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err("the app is closing".to_string());
            }
        }
        // The UI refreshed the view before answering: the helper counts.
        if self.read().tabs.contains_key(helper_tab_id) {
            Ok(())
        } else {
            Err("its tab did not come up".to_string())
        }
    }

    fn live_helpers(&self, task_id: &str) -> usize {
        self.read().live_helpers.get(task_id).copied().unwrap_or(0)
    }

    fn agent_idle(&self, tab_id: &str) -> bool {
        // A tab that is gone counts as idle: an ask to it then ends with the
        // idle notice instead of waiting out its timeout.
        self.read().tabs.get(tab_id).is_none_or(|t| t.idle)
    }
}

// ------------------------------------------------------------------ workspace

/// The hub and its host, as the workspace keeps them.
pub(crate) struct OoRuntime {
    pub handle: HubHandle,
    pub host: Arc<HarnessHost>,
    pub dir: PathBuf,
    /// Sessions whose agent the last `tmux list-panes` saw running; `None`
    /// before the first listing, without tmux, or when it failed.
    pub live: Option<std::collections::HashSet<String>>,
    /// Hub tab ids of agents opened in this run, and when: the sweep leaves
    /// them to the open path for [`FRESH_WINDOW`].
    pub opened: HashMap<String, std::time::Instant>,
    /// Helpers' opening prompts still to be typed in, by hub tab id: their
    /// launch could not take one on the command line.
    pub helper_prompts: HashMap<String, String>,
    /// Hub threads waiting for a helper tab's launch to settle, by app tab
    /// id (rendezvous senders: [`HelperOpen::done`]).
    pub helper_replies: HashMap<u64, crossbeam_channel::Sender<Result<(), String>>>,
}

impl HarnessWorkspace {
    /// The `oo` hub this app hosts, once it started.
    pub(crate) fn oo_hub(&self) -> Option<&HubHandle> {
        self.oo.as_ref().map(|o| &o.handle)
    }

    /// Start the hub (once, at launch, before the selected pane restores, so
    /// an agent that restore launches fresh gets its token), show cards
    /// still waiting from before a restart, and keep the hub's view and its
    /// clock going. [`Self::oo_after_restore`] then drops the tokens of tabs
    /// that died while the app was down.
    pub(crate) fn oo_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = hub_dir(&self.data_dir);
        let (spawn_tx, spawn_rx) = crossbeam_channel::unbounded::<SpawnRequest>();
        let (helper_tx, mut helper_rx) = futures::channel::mpsc::unbounded::<HelperOpen>();
        let host = Arc::new(HarnessHost::new(tmux_typer(), spawn_tx, helper_tx));
        let handle = match Hub::start(&dir, &self.data_dir, host.clone()) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("oo hub did not start in {}: {e}", dir.display());
                self.set_error_note(oo_hub_failed_note(&e));
                cx.notify();
                return;
            }
        };
        log::info!("oo hub serving at {} ({})", handle.url(), dir.display());
        // Brokers already running pick the check up from the slot.
        match self.oo_token_slot.write() {
            Ok(mut slot) => *slot = Some(handle.resolver()),
            Err(poisoned) => *poisoned.into_inner() = Some(handle.resolver()),
        }
        self.oo_spawn_requests = handle.pending_spawns();
        self.oo = Some(OoRuntime {
            handle,
            host,
            dir,
            live: None,
            opened: HashMap::new(),
            helper_prompts: HashMap::new(),
            helper_replies: HashMap::new(),
        });
        // Helpers the hub allowed, opened on this thread as they come (the
        // hub thread that asked waits for the answer).
        cx.spawn_in(window, async move |view, cx| {
            use futures::StreamExt as _;
            while let Some(open) = helper_rx.next().await {
                let alive = view.update_in(cx, |ws, window, cx| {
                    ws.oo_open_helper_for_hub(open, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let has_tmux = self.has_tmux;
        cx.spawn(async move |view, cx| {
            let mut n: u64 = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                n += 1;
                let cards: Vec<SpawnRequest> = spawn_rx.try_iter().collect();
                let sweep = n.is_multiple_of(5);
                // Which agents are running, asked of tmux off the UI thread.
                let live = if sweep && has_tmux {
                    cx.background_spawn(async { crate::tmux::pane_commands() })
                        .await
                        .map(|panes| live_agent_sessions(&panes))
                } else {
                    None
                };
                let work = view.update(cx, |ws, cx| {
                    ws.oo_take_cards(cards, cx);
                    // The sidebar's connector lines and the chrome's chip.
                    if ws.observe_oo_links() {
                        cx.notify();
                    }
                    if sweep && let Some(o) = ws.oo.as_mut() {
                        o.live = live;
                        o.opened.retain(|_, at| at.elapsed() < FRESH_WINDOW);
                    }
                    if sweep || n.is_multiple_of(2) {
                        ws.oo_refresh();
                    }
                    // Inbox messages held for a prompt, once it may be answered.
                    if sweep {
                        ws.retry_held_a2a_inbox(cx);
                    }
                    if !sweep {
                        return None;
                    }
                    let o = ws.oo.as_ref()?;
                    // Without tmux nothing can be typed: only the clock.
                    let routes = if has_tmux {
                        let routes = o.host.read().routes.clone();
                        settled_routes(&routes, &o.opened, std::time::Instant::now())
                    } else {
                        Vec::new()
                    };
                    Some((o.handle.hub(), routes))
                });
                let Ok(work) = work else { break };
                // Expiry, idle notices and queued asks all type into
                // terminals: off the UI thread.
                if let Some((hub, routes)) = work {
                    cx.background_spawn(async move {
                        hub.tick();
                        // Best tab first; one that can't take them passes
                        // them to the next.
                        for (task, worktree, tabs) in routes {
                            for tab in tabs {
                                if hub.flush_queued(&task, &worktree, &tab) > 0 {
                                    break;
                                }
                            }
                        }
                    })
                    .await;
                }
            }
        })
        .detach();
    }

    /// Revoke tokens of agent tabs that didn't survive the app being down:
    /// keep the tabs open now and every tab with a live `harness_*` tmux
    /// session. Skipped when tmux can't be asked: an empty answer would
    /// revoke all.
    /// After the selected pane restored: refresh the hub's view and drop
    /// the tokens of agent tabs that did not survive (the hub must know
    /// which did, so this runs after the restore, not with the start).
    pub(crate) fn oo_after_restore(&mut self, cx: &mut Context<Self>) {
        self.oo_refresh();
        self.oo_retain_after_restart(cx);
    }

    fn oo_retain_after_restart(&mut self, cx: &mut Context<Self>) {
        let has_tmux = self.has_tmux;
        cx.spawn(async move |view, cx| {
            let live = if has_tmux {
                cx.background_spawn(async { crate::tmux::try_live_sessions() })
                    .await
            } else {
                // Nothing outlives the app without tmux.
                Some(Vec::new())
            };
            let Some(live) = live else {
                log::warn!("oo: tmux did not list its sessions; keeping every agent token");
                return;
            };
            let _ = view.update(cx, |ws, _| {
                // Tabs open now (read here, not before the listing, so one
                // opened meanwhile keeps its new token).
                let keep: Vec<String> = tabs_to_keep(&live, &ws.oo_open_agent_tabs())
                    .into_iter()
                    .map(|id| ws.oo_hub_tab_id(id))
                    .collect();
                if let Some(hub) = ws.oo_hub() {
                    hub.retain_tabs(&keep);
                }
                ws.oo_refresh();
            });
        })
        .detach();
    }

    /// `oo_link_rows` for task `tid`; empty without a hub.
    pub(crate) fn oo_link_rows_for(
        &self,
        tid: &str,
    ) -> Vec<crate::workspace::ui::sidebar::links::A2aRow> {
        self.oo_hub()
            .map(|hub| oo_link_rows(&hub.requests_in(tid)))
            .unwrap_or_default()
    }

    /// The selected task's (or plain worktree's) connector rows (the
    /// chrome's chip).
    pub(crate) fn oo_link_summary(&self) -> Vec<crate::workspace::ui::sidebar::links::A2aRow> {
        let scope = self.resolve().and_then(|r| match r.task_id {
            Some(tid) => Some(tid),
            None => self
                .plain_worktree(&r.key)
                .map(|e| crate::workspace::plain_scope::worktree_scope_id(&e.id)),
        });
        match scope {
            Some(tid) => self.oo_link_rows_for(&tid),
            None => Vec::new(),
        }
    }

    /// Feed each active multi-repo task's requests to the connector-line
    /// tracker, and forget tasks that ended. Whether anything changed (the
    /// caller redraws).
    pub(crate) fn observe_oo_links(&mut self) -> bool {
        let multi: Vec<String> = self
            .task_store
            .active()
            .filter(|t| t.members.len() > 1 && !self.ending.contains_key(&t.id))
            .map(|t| t.id.clone())
            .collect();
        let snapshots: Vec<(String, Vec<_>)> = multi
            .iter()
            .map(|tid| (tid.clone(), self.oo_link_rows_for(tid)))
            .collect();
        let now = self.anim_secs();
        self.a2a_links
            .retain_tasks(|tid| multi.iter().any(|m| m == tid));
        let mut changed = false;
        for (tid, rows) in snapshots {
            changed |= self.a2a_links.observe(&tid, rows, now);
        }
        changed
    }

    /// App ids of every agent tab in a live pane set.
    fn oo_open_agent_tabs(&self) -> Vec<u64> {
        self.panes
            .values()
            .flat_map(|pane| pane.tabs.iter().filter(|t| t.agent.is_some()).map(|t| t.id))
            .collect()
    }

    /// A tab's id in the hub. Every agent tab is known by its app tab id
    /// (global across panes), except a helper, by the `oo-helper-…` id the
    /// hub gave it (kept in its mark, saved with its pane).
    pub(crate) fn oo_hub_tab_id(&self, tab: u64) -> String {
        match self.oo_helpers.get(&tab) {
            Some(mark) => mark.hub_tab.clone(),
            None => tab.to_string(),
        }
    }

    /// "helper of <caller>", for a helper tab.
    pub(crate) fn oo_helper_tooltip(&self, tab: u64) -> Option<String> {
        self.oo_helpers.get(&tab).map(helper_tab_tooltip)
    }

    /// Mint a token for `identity` (an agent being launched) and return the
    /// environment that carries it. `None` without a hub, or when the token
    /// could not be saved (the agent then runs without `oo`).
    pub(crate) fn oo_mint_env(&self, identity: Identity) -> Option<Vec<(String, String)>> {
        let o = self.oo.as_ref()?;
        match o.handle.mint_file(identity) {
            Ok(token) => Some(oo_env(
                &o.dir,
                &token,
                exe_dir().as_deref(),
                std::env::var_os("PATH").as_deref(),
            )),
            Err(e) => {
                log::warn!("oo: could not mint a token: {e}");
                None
            }
        }
    }

    /// The `oo` part of an agent tab's launch environment: its identity when
    /// it is a task's agent or a plain worktree's ([`Self::oo_scope_of`]),
    /// else nothing. Only agent tabs launch through here: a shell gets none.
    pub(crate) fn oo_launch_env(
        &self,
        r: &Resolved,
        tab_id: u64,
        excluded: bool,
    ) -> Vec<(String, String)> {
        let Some((task_id, worktree_id)) = self.oo_scope_of(r, excluded) else {
            return Vec::new();
        };
        self.oo_mint_env(Identity {
            task_id,
            worktree_id,
            tab_id: self.oo_hub_tab_id(tab_id),
            role: Role::Agent,
        })
        .unwrap_or_default()
    }

    /// The `oo` scope an agent launched in pane `r` acts for: a task pane's
    /// task and member, or for an active plain worktree's own pane (no task
    /// resolved, its key its registry id) the worktree's scope.
    pub(crate) fn oo_scope_of(&self, r: &Resolved, excluded: bool) -> Option<(String, String)> {
        let task_less = r.task_id.is_none();
        crate::workspace::plain_scope::oo_scope_for(&r.key, excluded, |key| {
            task_less && self.plain_worktree(key).is_some()
        })
    }

    /// The folder whose queued asks a new agent in pane `key` takes: a task
    /// member's or a plain worktree's (the coordinator has none queued).
    fn oo_flush_target(&self, key: &str) -> Option<(String, String)> {
        flush_target(key, |k| self.plain_worktree(k).is_some())
    }

    /// Rebuild the hub's view of tasks and agent tabs.
    pub(crate) fn oo_refresh(&mut self) {
        let Some(o) = self.oo.as_ref() else { return };
        let panes = self.oo_pane_facts();
        let tasks = self.oo_task_infos();
        let hub = &o.handle;
        let snap = build_snapshot(self.has_tmux, tasks, &panes, &|t| hub.has_tab(t));
        o.host.set_snapshot(snap);
    }

    /// Active tasks, home repo first, `members` in the order of `repos`;
    /// then each project's active plain worktree as a one-member scope of
    /// its own (named as its row is, slug = its scope id), so `oo spawn
    /// --task` finds a task first when a name is both.
    fn oo_task_infos(&self) -> Vec<TaskInfo> {
        let mut infos: Vec<TaskInfo> = self
            .task_store
            .active()
            .filter(|t| {
                let ok = crate::workspace::plain_scope::task_id_listable(&t.id);
                if !ok {
                    log::warn!("oo: task id {:?} is in the plain worktrees' namespace; not listed", t.id);
                }
                ok
            })
            .map(|t| {
                let home = t.home_member().map(|m| m.worktree_id.clone());
                let members: Vec<TaskMember> = t
                    .members
                    .iter()
                    .filter(|m| Some(&m.worktree_id) == home.as_ref())
                    .chain(
                        t.members
                            .iter()
                            .filter(|m| Some(&m.worktree_id) != home.as_ref()),
                    )
                    .map(|m| TaskMember {
                        repo: m.repo.clone(),
                        worktree_id: m.worktree_id.clone(),
                    })
                    .collect();
                TaskInfo {
                    created_at: t.created_at.clone(),
                    name: t.name.clone(),
                    slug: t.slug.clone(),
                    task_id: t.id.clone(),
                    repos: members.iter().map(|m| m.repo.clone()).collect(),
                    members,
                }
            })
            .collect();
        infos.extend(self.oo_plain_worktrees().map(|e| {
            let scope = crate::workspace::plain_scope::worktree_scope_id(&e.id);
            TaskInfo {
                created_at: e.created_at.clone(),
                name: e.name.clone(),
                slug: scope.clone(),
                task_id: scope,
                repos: vec![e.repo.clone()],
                members: vec![TaskMember {
                    repo: e.repo.clone(),
                    worktree_id: e.id.clone(),
                }],
            }
        }));
        infos
    }

    /// The projects' plain worktrees `oo` lists: active, no task's, of a
    /// project in the sidebar (a spawn card needs its row), and not being
    /// archived or deleted.
    fn oo_plain_worktrees(&self) -> impl Iterator<Item = &worktrees::WorktreeEntry> {
        self.manager
            .registry
            .active()
            .filter(|e| self.is_listed_plain_worktree(e) && !self.ending.contains_key(&e.id))
    }

    /// Every active task's panes (members, and the coordinator when it has
    /// one) with their agent tabs: from the live pane set, else, with tmux,
    /// from the saved record (pane sets restore lazily; their agents run on).
    fn oo_pane_facts(&self) -> Vec<PaneFacts> {
        use crate::panes_state::TabRecordKind as K;
        let tasks_root = self.data_dir.join("tasks");
        let live_sessions = self.oo.as_ref().and_then(|o| o.live.as_ref());
        let mut out = Vec::new();
        // Each scope's panes: `(scope, [(worktree id, repo, root, key)])`.
        type ScopePanes = (String, Vec<(String, String, PathBuf, String)>);
        let mut scopes: Vec<ScopePanes> = Vec::new();
        for task in self
            .task_store
            .active()
            .filter(|t| crate::workspace::plain_scope::task_id_listable(&t.id))
        {
            let mut panes: Vec<(String, String, PathBuf)> = task
                .members
                .iter()
                .map(|m| (m.worktree_id.clone(), m.repo.clone(), m.path.clone()))
                .collect();
            if super::coordinator::has_coordinator(task) {
                panes.push((
                    a2a_broker::COORDINATOR_TENANT.to_string(),
                    String::new(),
                    worktrees::task_coordinator_dir(&tasks_root, &task.slug),
                ));
            }
            let panes = panes
                .into_iter()
                .map(|(w, repo, root)| {
                    let key = a2a_broker::task_member_pane_key(&task.id, &w);
                    (w, repo, root, key)
                })
                .collect();
            scopes.push((task.id.clone(), panes));
        }
        // A plain worktree: its one pane, keyed by its registry id.
        for e in self.oo_plain_worktrees() {
            scopes.push((
                crate::workspace::plain_scope::worktree_scope_id(&e.id),
                vec![(e.id.clone(), e.repo.clone(), e.path.clone(), e.id.clone())],
            ));
        }
        for (scope, panes) in scopes {
            for (worktree_id, repo, root, key) in panes {
                let (tabs, active): (Vec<(u64, AgentKind)>, Option<u64>) =
                    if let Some(pane) = self.panes.get(&key) {
                        let tabs = pane
                            .tabs
                            .iter()
                            .filter_map(|t| t.agent.clone().map(|a| (t.id, a)))
                            .collect();
                        (tabs, Some(pane.active))
                    } else if self.has_tmux
                        && let Some(w) = self.panes_state.worktrees.get(&key)
                    {
                        let tabs = w
                            .tabs
                            .iter()
                            .filter_map(|t| match &t.kind {
                                K::Agent(a) => Some((t.id, a.clone())),
                                _ => None,
                            })
                            .collect();
                        (tabs, w.active)
                    } else {
                        (Vec::new(), None)
                    };
                if tabs.is_empty() {
                    continue;
                }
                let tabs = tabs
                    .into_iter()
                    .map(|(id, kind)| {
                        let session = crate::tmux::session_name(&key, id);
                        // A tab opened since the last listing is not in it.
                        let fresh = self
                            .oo
                            .as_ref()
                            .is_some_and(|o| o.opened.contains_key(&self.oo_hub_tab_id(id)));
                        TabFacts {
                            id,
                            hub_tab: self.oo_hub_tab_id(id),
                            kind: kind.as_str().to_string(),
                            state: self
                                .conductor
                                .state(&crate::conductor::AgentTarget::new(&root, Some(id))),
                            helper: self.oo_helpers.get(&id).map(|m| HelperFacts {
                                label: m.label.clone(),
                                of_name: m.of_name.clone(),
                            }),
                            live: fresh || live_sessions.is_none_or(|l| l.contains(&session)),
                        }
                    })
                    .collect();
                out.push(PaneFacts {
                    task_id: scope.clone(),
                    stopped: self.missing_agents.contains(&key),
                    worktree_id,
                    repo,
                    root,
                    key,
                    active,
                    tabs,
                });
            }
        }
        out
    }

    /// An agent tab started in pane `key`: refresh the hub's view, then,
    /// once its CLI is in the foreground and has settled, type in the asks
    /// queued for its folder. The sweep leaves the tab alone meanwhile.
    pub(crate) fn oo_agent_opened(&mut self, key: &str, tab: u64) {
        let hub_tab = self.oo_hub_tab_id(tab);
        let has_tmux = self.has_tmux;
        let Some(o) = self.oo.as_mut() else { return };
        if !o.handle.has_tab(&hub_tab) {
            // Not an `oo` agent (a factory stage, say).
            return;
        }
        o.opened.insert(hub_tab.clone(), std::time::Instant::now());
        let hub = o.handle.hub();
        let host = o.host.clone();
        let typed_prompt = o.helper_prompts.remove(&hub_tab);
        let helper = self.oo_helpers.contains_key(&tab);
        self.oo_refresh();
        if helper {
            // A helper takes none of its folder's queued asks (they are for
            // the folder's own agent). Its prompt, when the launch could
            // not carry it, is typed in once its CLI is up.
            if let (true, Some(prompt)) = (has_tmux, typed_prompt) {
                let session = crate::tmux::session_name(key, tab);
                // Its own thread: the wait sleeps up to ~33 s (longer while
                // the helper shows a prompt), which must not hold a
                // background-pool thread other launches need.
                let typed = std::thread::Builder::new()
                    .name("oo-helper-prompt".into())
                    .spawn(move || {
                        let waiting = || host.read().tabs.get(&hub_tab).is_some_and(|t| t.waiting);
                        match helper_prompt_outcome(
                            || wait_until_agent_ready(&session),
                            waiting,
                            Duration::from_secs(1),
                            || crate::tmux::send_keys_to_agent(&session, &prompt),
                        ) {
                            HelperPrompt::Typed => {}
                            HelperPrompt::Exited => {
                                log::info!("oo: the helper in {session} exited before its prompt");
                                report_helper_exited(&hub, &hub_tab);
                            }
                            HelperPrompt::NotTyped => {
                                log::warn!("oo: could not type the helper's prompt into {session}");
                            }
                        }
                    });
                if let Err(e) = typed {
                    log::warn!("oo: could not start typing a helper's prompt: {e}");
                }
            }
            return;
        }
        // Without tmux nothing can be typed in; the coordinator has nothing
        // queued to it.
        let (true, Some((task_id, worktree_id))) = (has_tmux, self.oo_flush_target(key)) else {
            return;
        };
        let session = crate::tmux::session_name(key, tab);
        // Its own thread, not the background pool: the wait sleeps up to
        // ~33 s, and several agents opening at once (a restore, a
        // multi-repo task) would hold pool threads that their own launches
        // and the helper opens `answer_off_pool` waits for need. The thread
        // flushes into the hub itself; nothing comes back to the UI.
        let flushing = std::thread::Builder::new()
            .name("oo-agent-ready".into())
            .spawn(move || {
                if wait_until_agent_ready(&session) {
                    hub.flush_queued(&task_id, &worktree_id, &hub_tab);
                } else {
                    log::info!("oo: {session} never showed its agent; the sweep will try later");
                }
            });
        if let Err(e) = flushing {
            log::warn!("oo: could not start waiting for an agent to type its queued asks: {e}");
        }
    }

    /// Agent tab `tab`'s launch will not run its agent (no CLI to start, or
    /// the launch failed): the token minted for it stops working and its
    /// file goes, rather than waiting for the tab to close.
    pub(crate) fn oo_launch_unused(&mut self, tab: u64) {
        let hub_tab = self.oo_hub_tab_id(tab);
        if let Some(o) = self.oo.as_ref() {
            revoke_closed_tab(&o.handle, &hub_tab);
        }
    }

    /// Tab `tab` closed: its token stops working.
    pub(crate) fn oo_tab_closed(&mut self, tab: u64) {
        // Its hub id first: a helper's lives in its mark.
        let hub_tab = self.oo_hub_tab_id(tab);
        if let Some(o) = self.oo.as_mut() {
            o.opened.remove(&hub_tab);
            o.helper_prompts.remove(&hub_tab);
            revoke_closed_tab(&o.handle, &hub_tab);
        }
        // A helper still launching: its hub thread hears it closed.
        if let Some(done) = self.oo.as_mut().and_then(|o| o.helper_replies.remove(&tab)) {
            let _ = done.try_send(Err("its tab was closed".to_string()));
        }
        // A closed helper frees its task's slot at this refresh, and its
        // saved request goes.
        if let Some(mark) = self.oo_helpers.remove(&tab) {
            for w in self.panes_state.worktrees.values_mut() {
                w.helpers.remove(&tab);
            }
            if let Some(file) = &mark.prompt_file {
                let _ = std::fs::remove_file(file);
            }
        }
        self.oo_refresh();
    }

    /// A task is being archived or deleted: its tokens and open requests
    /// end. Off the UI thread: the hub tells askers in other tasks, which
    /// types into their terminals.
    pub(crate) fn oo_task_ended(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let Some(hub) = self.oo_hub().map(|h| h.hub()) else {
            return;
        };
        let task_id = task_id.to_string();
        cx.background_spawn(async move { hub.revoke_task(&task_id) })
            .detach();
    }
}

// ------------------------------------------------------------------ helpers

impl HarnessWorkspace {
    /// A helper's tab `tab_id` is being launched: mark it (so its hub id is
    /// the helper's), keep its prompt for typing in when the launch can't
    /// carry it, and return the `oo` env minted for it.
    pub(crate) fn oo_helper_tab_opening(&mut self, tab_id: u64, helper: &HelperLaunch) -> EnvPairs {
        self.oo_helpers.insert(tab_id, helper.mark.clone());
        if !helper.inline
            && let Some(o) = self.oo.as_mut()
        {
            o.helper_prompts
                .insert(helper.mark.hub_tab.clone(), helper.prompt.clone());
        }
        helper.env.clone()
    }

    /// The hub asked for a helper (on a hub thread that now waits): open
    /// its tab. The answer goes back once its launch is settled
    /// ([`Self::oo_helper_launched`]): a helper whose CLI never starts is
    /// not reported as joined. Answers go over a rendezvous with
    /// `try_send`, so one the hub thread no longer waits for fails at once
    /// and the tab is closed (its token revoked).
    pub(crate) fn oo_open_helper_for_hub(
        &mut self,
        open: HelperOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let still_wanted = self
            .oo_hub()
            .and_then(|h| h.hub().request(&open.req.id))
            .is_some_and(|r| r.is_opening());
        let opened = if still_wanted {
            self.oo_open_helper(&open.req, &open.hub_tab, window, cx)
        } else {
            Err("the request was settled while it opened".to_string())
        };
        match opened {
            Ok((_, tab)) => {
                if let Some(o) = self.oo.as_mut() {
                    o.helper_replies.insert(tab, open.done);
                }
            }
            Err(e) => {
                log::warn!(
                    "oo: helper {} for {} not opened: {e}",
                    open.req.label,
                    open.req.id
                );
                if still_wanted {
                    // The user said yes: say why nothing opened.
                    self.set_note(format!("The {} could not open: {e}", open.req.label));
                    cx.notify();
                }
                let _ = open.done.try_send(Err(e));
            }
        }
    }

    /// Whether helper tab `tab` still waits for its launch to settle.
    pub(crate) fn oo_helper_waiting(&self, tab: u64) -> bool {
        self.oo
            .as_ref()
            .is_some_and(|o| o.helper_replies.contains_key(&tab))
    }

    /// A helper's launch settled (`started`: its terminal and CLI came up).
    /// Tell the hub thread waiting on it: joined once the hub's view counts
    /// it, else why not, closing the tab. A hub thread that stopped waiting
    /// gets its tab closed too.
    pub(crate) fn oo_helper_launched(
        &mut self,
        key: &str,
        tab: u64,
        started: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.oo_helper_waiting(tab) {
            return;
        }
        if !started {
            self.oo_helper_failed(key, tab, "its terminal did not start", window, cx);
            return;
        }
        self.oo_refresh();
        let hub_tab = self.oo_hub_tab_id(tab);
        let counted = self
            .oo
            .as_ref()
            .is_some_and(|o| o.host.read().tabs.contains_key(&hub_tab));
        if !counted {
            self.oo_helper_failed(key, tab, "its tab did not come up", window, cx);
            return;
        }
        let Some(done) = self.oo.as_mut().and_then(|o| o.helper_replies.remove(&tab)) else {
            return;
        };
        if done.try_send(Ok(())).is_err() {
            log::warn!("oo: the hub stopped waiting for helper tab {tab}; closing it");
            self.close_tab_in(key, tab, window, cx);
        }
    }

    /// A helper's launch failed: close its tab (revoking its token), say
    /// why, and tell the hub thread so the caller hears it was denied.
    pub(crate) fn oo_helper_failed(
        &mut self,
        key: &str,
        tab: u64,
        why: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = self.oo.as_mut().and_then(|o| o.helper_replies.remove(&tab));
        let label = self
            .oo_helpers
            .get(&tab)
            .map(|m| m.label.clone())
            .unwrap_or_else(|| "helper".to_string());
        self.close_tab_in(key, tab, window, cx);
        self.set_note(format!("The {label} could not open: {why}"));
        cx.notify();
        if let Some(done) = done {
            let _ = done.try_send(Err(why.to_string()));
        }
    }

    /// Open an allowed helper as a new agent tab of `req.kind` in the
    /// target member's folder, without moving the user's view: the user's
    /// configured command for that agent, no factory or unattended flags,
    /// the hub's helper prompt as its first turn, a token minted with
    /// `Role::Helper`. Returns `(pane key, tab id)`; its launch settles
    /// later.
    fn oo_open_helper(
        &mut self,
        req: &SpawnRequest,
        hub_tab: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(String, u64), String> {
        // Archived or deleted meanwhile: its tokens are being revoked and
        // its panes are gone. Checked on this (the UI) thread, as
        // `start_end` marks it, so the two can't race.
        if scope_is_ending(&self.ending, &req.task_id) {
            return Err(format!("{} is ending", req.task_name));
        }
        if !self.has_tmux {
            return Err(NEEDS_TMUX.to_string());
        }
        let kind = super::agents::enabled_agents(&self.prefs)
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(req.kind.trim()))
            .ok_or_else(|| format!("{} is not one of your agents", req.kind))?;
        // A task's member, or a project's plain worktree (its own scope).
        let key = crate::workspace::plain_scope::scope_pane_key(&req.task_id, &req.worktree_id);
        let plain = crate::workspace::plain_scope::scope_worktree_id(&req.task_id).is_some();
        // A member that left the task resolves to the task's home: refuse.
        let target = self
            .resolve_selection(&crate::workspace::plain_scope::scope_selection(
                &req.task_id,
                &req.worktree_id,
            ))
            .filter(|r| r.key == key && (!plain || r.task_id.is_none()))
            .ok_or_else(|| format!("{} is no longer in {}", req.repo, req.task_name))?;
        // Where a prompt too long for the launch line is saved: the task's
        // `a2a/helpers`, or the plain worktree's state folder.
        let helpers_dir = if plain {
            self.plain_worktree_of_scope(&req.task_id)
                .map(|e| ::oo_hub::worktree_state_dir(&self.data_dir, &e.id).join("helpers"))
        } else {
            self.task_store.get(&req.task_id).map(|t| {
                self.data_dir
                    .join("tasks")
                    .join(&t.slug)
                    .join("a2a")
                    .join("helpers")
            })
        }
        .ok_or_else(|| format!("{} is no longer active", req.task_name))?;
        let prompt = ::oo_hub::helper_opening_prompt(
            &req.from_name,
            &req.task_id,
            &req.task_name,
            &crate::platform::OS.shell_path(&target.path),
            &req.id,
            &req.message,
        );
        let file = helpers_dir.join(format!("{}.md", req.id));
        let (turn, to_file) = helper_turn(&prompt, &file);
        let prompt_file = if to_file {
            // In a folder agents can write: every folder from the data
            // folder down is opened without following a link.
            let written =
                os_compat::private_fs::write_private_under(&self.data_dir, &file, prompt.as_bytes());
            // A refused write leaves nothing behind, and a path through a
            // link is not one to remove.
            if let Err(e) = written {
                return Err(format!("could not save its request: {e}"));
            }
            Some(file)
        } else {
            None
        };
        let forget_file = |f: &Option<PathBuf>| {
            if let Some(f) = f {
                let _ = std::fs::remove_file(f);
            }
        };
        let identity = Identity {
            task_id: req.task_id.clone(),
            worktree_id: req.worktree_id.clone(),
            tab_id: hub_tab.to_string(),
            role: Role::Helper {
                of_tab: req.from.tab_id.clone(),
                of_task: req.from.task_id.clone(),
            },
        };
        let Some(env) = self.oo_mint_env(identity) else {
            forget_file(&prompt_file);
            return Err("its token could not be saved".to_string());
        };
        let label = helper_tab_title(&req.label, &req.kind);
        let launch = HelperLaunch {
            prompt: turn,
            inline: super::state::takes_first_prompt(&kind) && !self.has_command_override(&kind),
            mark: HelperMark {
                hub_tab: hub_tab.to_string(),
                label: label.clone(),
                helper_of: (req.from.task_id.clone(), req.from.tab_id.clone()),
                of_name: req.from_name.clone(),
                prompt_file: prompt_file.clone(),
            },
            env,
        };
        let Some(tab) = self.open_agent_tab_at(
            target,
            kind,
            Some(FirstTurn::Helper(launch)),
            Some(label),
            window,
            cx,
        ) else {
            if let Some(hub) = self.oo_hub() {
                hub.revoke_tab(hub_tab);
            }
            forget_file(&prompt_file);
            return Err(format!("no tab could open in {}", req.repo));
        };
        // Live from now (before the next tmux listing sees it).
        if let Some(o) = self.oo.as_mut() {
            o.opened
                .insert(hub_tab.to_string(), std::time::Instant::now());
        }
        self.oo_refresh();
        Ok((key, tab))
    }

    /// Spawn requests the hub just sent: shown as cards (once each), and
    /// named in a notification. Cards the hub settled meanwhile (answered,
    /// expired, their task archived) go.
    pub(crate) fn oo_take_cards(&mut self, fresh: Vec<SpawnRequest>, cx: &mut Context<Self>) {
        let mut changed = false;
        for req in fresh {
            if self.oo_spawn_requests.iter().any(|r| r.id == req.id) {
                continue;
            }
            crate::notifier::notify_spawn_request(
                &super::ui::spawn_card::card_title(&req),
                &super::ui::spawn_card::notification_body(&req),
                &req.worktree_id,
                &self.prefs.notify_sound,
            );
            self.oo_spawn_requests.push(req);
            changed = true;
        }
        if let Some(hub) = self.oo_hub().map(HubHandle::hub) {
            let before = self.oo_spawn_requests.len();
            self.oo_spawn_requests.retain(|r| {
                hub.request(&r.id)
                    .is_some_and(|q| q.state == ::oo_hub::RequestState::AwaitingApproval)
            });
            changed |= self.oo_spawn_requests.len() != before;
        }
        let ids: Vec<&str> = self
            .oo_spawn_requests
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        self.oo_spawn_answering
            .retain(|id| ids.contains(&id.as_str()));
        if let Some((task, wt)) = &self.oo_spawn_card
            && !self
                .oo_spawn_requests
                .iter()
                .any(|r| &r.task_id == task && &r.worktree_id == wt)
        {
            self.oo_spawn_card = None;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// The user answered spawn card `id`. The hub opens the helper (or
    /// tells the caller no) on a background thread: opening waits on this
    /// thread, which must stay free.
    pub(crate) fn oo_answer_spawn(
        &mut self,
        id: &str,
        answer: SpawnAnswer,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.oo_hub().map(HubHandle::hub) else {
            return;
        };
        if !self.oo_spawn_answering.insert(id.to_string()) {
            return;
        }
        cx.notify();
        let id = id.to_string();
        // Its own thread, not the background pool (see `answer_off_pool`).
        let answered = answer_off_pool(hub, id.clone(), answer);
        cx.spawn(async move |view, cx| {
            let res = answered.await;
            let _ = view.update(cx, |ws, cx| {
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        log::warn!("oo: answering spawn {id}: {e}");
                        ws.set_note(format!("That helper request was already settled: {e}"));
                    }
                    // The answer never reached the hub: the card stays
                    // (the request still awaits approval) to answer again.
                    Err(_) => {
                        ws.set_note(
                            "Couldn't send your answer to that helper request; try again."
                                .to_string(),
                        );
                    }
                }
                ws.oo_spawn_answering.remove(&id);
                // Keeps only cards the hub still awaits an answer for.
                ws.oo_take_cards(Vec::new(), cx);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Whether hub scope `scope` (a task id, or a plain worktree's
/// `worktree:` scope) is being archived or deleted.
fn scope_is_ending(ending: &HashMap<String, super::lifecycle::EndKind>, scope: &str) -> bool {
    let id = crate::workspace::plain_scope::scope_worktree_id(scope).unwrap_or(scope);
    ending.contains_key(id)
}

/// Answer spawn card `id` on a thread of its own; the result arrives on
/// the returned receiver.
///
/// Not on GPUI's background pool: allowing a spawn opens the helper, and
/// the hub waits (up to [`HELPER_OPEN_WAIT`], and others queue behind its
/// spawn lock) for a launch that itself runs on that pool (the command
/// lookup, `wait_for_session`, the readiness wait). Several approvals at
/// once could hold every pool thread and starve the launches they wait
/// for, failing spawns the user allowed.
pub(crate) fn answer_off_pool(
    hub: Arc<Hub>,
    id: String,
    answer: SpawnAnswer,
) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("oo-answer-spawn".into())
        .spawn(move || {
            let _ = tx.send(hub.answer_spawn(&id, answer));
        });
    if let Err(e) = spawned {
        log::warn!("oo: could not start a thread to answer a spawn: {e}");
    }
    rx
}

/// The toast when the hub could not start: agents launched in this run get
/// no `oo`.
pub(crate) fn oo_hub_failed_note(e: &std::io::Error) -> String {
    format!(
        "Agents can't work together with oo in this run: its hub didn't start ({e}). Restart openOrchestra to try again."
    )
}

/// The folder whose queued asks a new agent in pane `key` takes: a member
/// folder's, or a plain worktree's (`plain(key)`: `key` is an active plain
/// worktree's registry id). The coordinator has none queued to it.
pub(crate) fn flush_target(key: &str, plain: impl Fn(&str) -> bool) -> Option<(String, String)> {
    crate::workspace::plain_scope::oo_scope_for(key, false, plain)
        .filter(|(_, w)| w != a2a_broker::COORDINATOR_TENANT)
}

/// The tab closed: whatever token it had is refused from now on.
pub(crate) fn revoke_closed_tab(hub: &Hub, hub_tab: &str) {
    hub.revoke_tab(hub_tab);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A POST to the hub through `oo`'s own client, so these tests see
    /// the answer exactly as an agent's `oo` does.
    fn post(
        hub: &HubHandle,
        token: &str,
        path: &str,
        body: serde_json::Value,
    ) -> (u16, serde_json::Value) {
        oo_cli::exchange(hub.addr(), token, path, &body).unwrap()
    }

    fn member_key(wt: &str) -> String {
        a2a_broker::task_member_pane_key("task-a", wt)
    }

    fn tab(id: u64, state: Option<AgentState>) -> TabFacts {
        TabFacts {
            id,
            hub_tab: id.to_string(),
            kind: "claude".into(),
            state,
            helper: None,
            live: true,
        }
    }

    fn dead(id: u64) -> TabFacts {
        TabFacts {
            live: false,
            ..tab(id, Some(AgentState::Running))
        }
    }

    fn pane(wt: &str, repo: &str, active: Option<u64>, tabs: Vec<TabFacts>) -> PaneFacts {
        PaneFacts {
            task_id: "task-a".into(),
            worktree_id: wt.into(),
            repo: repo.into(),
            root: PathBuf::from(format!("/w/{repo}")),
            key: member_key(wt),
            active,
            stopped: false,
            tabs,
        }
    }

    fn alpha() -> TaskInfo {
        TaskInfo {
            created_at: "1".into(),
            name: "Alpha".into(),
            slug: "alpha".into(),
            task_id: "task-a".into(),
            repos: vec!["api".into(), "web".into()],
            members: vec![
                TaskMember {
                    repo: "api".into(),
                    worktree_id: "wt-api".into(),
                },
                TaskMember {
                    repo: "web".into(),
                    worktree_id: "wt-web".into(),
                },
            ],
        }
    }

    fn names(snap: &OoSnapshot) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = snap.agents["task-a"]
            .iter()
            .map(|a| (a.name.clone(), a.tab_id.clone()))
            .collect();
        v.sort();
        v
    }

    /// Types into a fake terminal: records `(hub tab, line)`; tabs listed in
    /// `dead` have no agent running.
    struct FakeTerm {
        typed: Mutex<Vec<(String, String)>>,
        dead: Mutex<Vec<u64>>,
    }

    fn fake_term() -> (Arc<FakeTerm>, Typer) {
        let term = Arc::new(FakeTerm {
            typed: Mutex::new(Vec::new()),
            dead: Mutex::new(Vec::new()),
        });
        let t = term.clone();
        let typer: Typer = Arc::new(move |tab: &OoTab, line: &str| {
            if t.dead.lock().unwrap().contains(&tab.tab) {
                return Typed::NotRunning;
            }
            t.typed
                .lock()
                .unwrap()
                .push((tab.tab.to_string(), line.to_string()));
            Typed::Sent
        });
        (term, typer)
    }

    fn agent_id(task: &str, wt: &str, tab: &str) -> Identity {
        Identity {
            task_id: task.into(),
            worktree_id: wt.into(),
            tab_id: tab.into(),
            role: Role::Agent,
        }
    }

    /// A real hub on a temp folder, served by a `HarnessHost` typing into a
    /// fake terminal.
    struct Rig {
        _dir: tempfile::TempDir,
        hub: HubHandle,
        host: Arc<HarnessHost>,
        term: Arc<FakeTerm>,
        /// What the UI thread would drain: helpers the hub wants opened.
        helpers: futures::channel::mpsc::UnboundedReceiver<HelperOpen>,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let (term, typer) = fake_term();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (htx, helpers) = futures::channel::mpsc::unbounded();
        let host = Arc::new(HarnessHost::new(typer, tx, htx));
        // Long-polls return quickly: the tests answer after `ask` returns.
        let config = ::oo_hub::HubConfig {
            long_poll: Duration::from_millis(200),
            ..Default::default()
        };
        let hub = Hub::start_with(
            &dir.path().join("oo"),
            &dir.path().join("data"),
            host.clone(),
            config,
        )
        .unwrap();
        Rig {
            _dir: dir,
            hub,
            host,
            term,
            helpers,
        }
    }

    impl Rig {
        fn refresh(&self, panes: &[PaneFacts]) {
            let hub = &self.hub;
            self.host
                .set_snapshot(build_snapshot(true, vec![alpha()], panes, &|t| {
                    hub.has_tab(t)
                }));
        }
    }

    #[test]
    fn agent_names_route_repo_to_active_tab_else_latest_live() {
        let all_live = |ids: &[u64]| ids.iter().map(|i| (*i, true)).collect::<Vec<_>>();
        assert_eq!(route_order(&all_live(&[3, 7, 5]), Some(3)), vec![3, 7, 5]);
        // The active tab is a shell (no agent): the newest agent tab.
        assert_eq!(route_order(&all_live(&[3, 7, 5]), Some(4)), vec![7, 5, 3]);
        assert_eq!(route_order(&all_live(&[3, 7]), None), vec![7, 3]);
        // Live before dead, even when the dead one is active and newer.
        assert_eq!(
            route_order(&[(3, true), (7, false), (5, true)], Some(7)),
            vec![5, 3, 7]
        );

        let with_token = |t: &str| t != "9";
        // api: agents in tabs 3 and 7, the user on 3; tab 9 is a factory
        // stage (no token), so it is no one's agent.
        let api = pane(
            "wt-api",
            "api",
            Some(3),
            vec![
                tab(3, Some(AgentState::Idle)),
                tab(7, Some(AgentState::Running)),
                tab(9, None),
            ],
        );
        let snap = build_snapshot(true, vec![alpha()], std::slice::from_ref(&api), &with_token);
        assert_eq!(
            names(&snap),
            vec![("api".into(), "3".into()), ("api-7".into(), "7".into())]
        );
        assert_eq!(
            snap.routes,
            vec![(
                "task-a".into(),
                "wt-api".into(),
                vec!["3".to_string(), "7".to_string()]
            )]
        );
        assert!(snap.tabs["3"].idle && !snap.tabs["7"].idle);
        assert!(snap.tabs["3"].repo_named && !snap.tabs["7"].repo_named);
        assert!(
            snap.agents["task-a"]
                .iter()
                .any(|a| a.tab_id == "7" && a.busy)
        );
        assert!(!snap.tabs.contains_key("9"));

        // The user moved to a shell tab: the repo name follows the newest agent.
        let moved = PaneFacts {
            active: Some(4),
            ..api.clone()
        };
        let snap = build_snapshot(
            true,
            vec![alpha()],
            std::slice::from_ref(&moved),
            &with_token,
        );
        assert_eq!(
            names(&snap),
            vec![("api".into(), "7".into()), ("api-3".into(), "3".into())]
        );

        // The active tab's agent exited (the tab is a shell now): the name
        // goes to the newest LIVE agent, the dead tab keeps only its own
        // name, is idle, and takes no queued asks.
        let exited = pane(
            "wt-api",
            "api",
            Some(3),
            vec![dead(3), tab(7, Some(AgentState::Running))],
        );
        let snap = build_snapshot(
            true,
            vec![alpha()],
            std::slice::from_ref(&exited),
            &with_token,
        );
        assert_eq!(
            names(&snap),
            vec![("api".into(), "7".into()), ("api-3".into(), "3".into())]
        );
        assert!(snap.tabs["3"].idle && !snap.tabs["3"].repo_named);
        assert_eq!(snap.routes[0].2, vec!["7".to_string()]);

        // No live agent: the repo name is free (asks to it queue), no route.
        let none = pane("wt-api", "api", Some(3), vec![dead(3)]);
        let snap = build_snapshot(
            true,
            vec![alpha()],
            std::slice::from_ref(&none),
            &with_token,
        );
        assert_eq!(names(&snap), vec![("api-3".into(), "3".into())]);
        assert!(snap.routes.is_empty());

        // A coordinator is listed as such and routes nothing queued; a
        // STOPPED pane's tabs count as dead.
        let coord = PaneFacts {
            worktree_id: a2a_broker::COORDINATOR_TENANT.into(),
            repo: String::new(),
            key: a2a_broker::coordinator_pane_key("task-a"),
            ..pane("x", "", Some(11), vec![tab(11, None)])
        };
        let web = PaneFacts {
            stopped: true,
            ..pane("wt-web", "web", Some(12), vec![tab(12, None)])
        };
        let snap = build_snapshot(true, vec![alpha()], &[moved, coord, web], &with_token);
        assert_eq!(
            names(&snap),
            vec![
                ("api".into(), "7".into()),
                ("api-3".into(), "3".into()),
                ("coordinator".into(), "11".into()),
                ("web-12".into(), "12".into()),
            ]
        );
        assert_eq!(snap.routes.len(), 1);
        // Unknown state is not idle (an agent that reports nothing never
        // gets "went idle"); a dead or gone tab is.
        let rig = rig();
        rig.host.set_snapshot(snap);
        assert!(!rig.host.agent_idle("11"));
        assert!(rig.host.agent_idle("12"));
        assert!(rig.host.agent_idle("3"));
        assert!(!rig.host.agent_idle("7"));
        assert!(rig.host.agent_idle("99"));
    }

    #[test]
    fn a_fresh_tab_is_left_to_the_open_path() {
        let now = std::time::Instant::now();
        let routes = vec![
            (
                "task-a".to_string(),
                "wt-api".to_string(),
                vec!["3".to_string(), "7".to_string()],
            ),
            (
                "task-a".to_string(),
                "wt-web".to_string(),
                vec!["12".to_string()],
            ),
        ];
        let mut opened = HashMap::new();
        // 7 opened just now, 12 a moment ago; 3 was restored (never opened
        // in this run).
        opened.insert("7".to_string(), now);
        opened.insert("12".to_string(), now - Duration::from_secs(5));
        assert_eq!(
            settled_routes(&routes, &opened, now),
            vec![(
                "task-a".to_string(),
                "wt-api".to_string(),
                vec!["3".to_string()]
            )]
        );
        // Past the window they are fair game.
        let later = now + FRESH_WINDOW;
        assert_eq!(settled_routes(&routes, &opened, later), routes);
        // Ready means the agent, not a shell, has the foreground.
        assert!(foreground_is_agent("claude\n"));
        assert!(foreground_is_agent("node"));
        assert!(!foreground_is_agent("zsh"));
        assert!(!foreground_is_agent("-bash"));
        assert!(!foreground_is_agent(""));
    }

    #[test]
    fn inject_line_is_one_line_and_framed() {
        let r = rig();
        let api = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        let web = r.hub.mint(agent_id("task-a", "wt-web", "8")).unwrap();
        r.refresh(&[
            pane(
                "wt-api",
                "api",
                Some(3),
                vec![tab(3, Some(AgentState::Running))],
            ),
            pane(
                "wt-web",
                "web",
                Some(8),
                vec![tab(8, Some(AgentState::Running))],
            ),
        ]);
        let (s, v) = post(
            &r.hub,
            &api,
            "/v1/ask",
            serde_json::json!({"to": "web", "text": "two\nlines\r\nhere", "timeout_min": 1}),
        );
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["state"], "pending");
        let typed = r.term.typed.lock().unwrap().clone();
        let (to, line) = typed.first().cloned().unwrap();
        assert_eq!(to, "8");
        let id = v["id"].as_str().unwrap().to_string();
        assert_eq!(
            line,
            format!(
                "[oo] from api (Alpha): two lines here (reply with: oo reply {id} \"<answer>\")"
            )
        );
        assert!(!line.contains('\n') && !line.contains('\r'));
        let (s, _) = post(
            &r.hub,
            &web,
            "/v1/reply",
            serde_json::json!({"id": id, "text": "done\nok"}),
        );
        assert_eq!(s, 200);
        let typed = r.term.typed.lock().unwrap().clone();
        assert_eq!(
            typed.last().unwrap(),
            &(
                "3".to_string(),
                format!("[oo] reply from web to {id}: done ok")
            )
        );
    }

    #[test]
    fn queued_message_flushes_when_agent_opens() {
        let r = rig();
        let api = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        // web has no agent running.
        r.refresh(&[pane(
            "wt-api",
            "api",
            Some(3),
            vec![tab(3, Some(AgentState::Running))],
        )]);
        let (s, v) = post(
            &r.hub,
            &api,
            "/v1/ask",
            serde_json::json!({"to": "web", "text": "run the tests"}),
        );
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["state"], "queued");
        assert_eq!(v["notice"], "queued until an agent opens in web");
        let id = v["id"].as_str().unwrap().to_string();
        assert!(r.term.typed.lock().unwrap().is_empty(), "nothing typed yet");

        // An agent opens in web: it gets a token at launch, the view is
        // refreshed, and the open path flushes the folder into that tab.
        r.hub.mint(agent_id("task-a", "wt-web", "12")).unwrap();
        r.refresh(&[
            pane(
                "wt-api",
                "api",
                Some(3),
                vec![tab(3, Some(AgentState::Running))],
            ),
            pane(
                "wt-web",
                "web",
                Some(12),
                vec![tab(12, Some(AgentState::Running))],
            ),
        ]);
        let key = member_key("wt-web");
        let (task, wt) = flush_target(&key, |_| false).unwrap();
        assert_eq!(r.hub.flush_queued(&task, &wt, "12"), 1);
        let typed = r.term.typed.lock().unwrap().clone();
        assert_eq!(
            typed,
            vec![(
                "12".to_string(),
                format!(
                    "[oo] from api (Alpha): run the tests (reply with: oo reply {id} \"<answer>\")"
                )
            )]
        );
        assert_eq!(
            r.hub.request(&id).unwrap().state,
            ::oo_hub::RequestState::Pending
        );
        assert_eq!(r.hub.request(&id).unwrap().tab_id.as_deref(), Some("12"));
        // The coordinator pane takes nothing queued for a folder.
        assert_eq!(
            flush_target(&a2a_broker::coordinator_pane_key("task-a"), |_| true),
            None
        );
        // A plain worktree's agent takes what was queued for its folder.
        assert_eq!(
            flush_target("app/x", |k| k == "app/x"),
            Some(("worktree:app/x".to_string(), "app/x".to_string()))
        );
        assert_eq!(flush_target("main:app", |_| false), None);
    }

    #[test]
    fn a_dead_member_agent_queues_and_a_dead_helper_is_unavailable() {
        let at = |member: bool| OoTab {
            task_id: "task-a".into(),
            worktree_id: "wt-web".into(),
            key: member_key("wt-web"),
            tab: 12,
            root: PathBuf::from("/w/web"),
            name: "web".into(),
            repo_named: member,
            idle: false,
            waiting: false,
        };
        let to = Target {
            task_id: "task-a".into(),
            worktree_id: "wt-web".into(),
            tab_id: Some("12".into()),
        };
        let dead = |_: &OoTab, _: &str| Typed::NotRunning;
        let live = |_: &OoTab, _: &str| Typed::Sent;
        let unsure = |_: &OoTab, _: &str| Typed::NoEvidence;
        assert_eq!(
            deliver_to(true, &to, Some(&at(true)), "x", &dead),
            Delivery::Queued
        );
        // A dead tab asked by its own `<repo>-<id>` name (or a helper):
        // fails at once.
        assert_eq!(
            deliver_to(true, &to, Some(&at(false)), "x", &dead),
            Delivery::Unavailable("web is not running".into())
        );
        assert!(matches!(
            deliver_to(true, &to, Some(&at(true)), "x", &unsure),
            Delivery::Unavailable(_)
        ));
        assert_eq!(
            deliver_to(true, &to, Some(&at(true)), "x", &live),
            Delivery::Delivered
        );
        // No tmux: nothing can be typed anywhere.
        assert_eq!(
            deliver_to(false, &to, Some(&at(true)), "x", &live),
            Delivery::Unavailable("Agent collaboration needs tmux".into())
        );
        // A closed tab.
        assert!(matches!(
            deliver_to(true, &to, None, "x", &live),
            Delivery::Unavailable(_)
        ));
        // A folder with no agent.
        let folder = Target { tab_id: None, ..to };
        assert_eq!(
            deliver_to(true, &folder, None, "x", &live),
            Delivery::Queued
        );
    }

    #[test]
    fn a_line_for_an_agent_at_a_prompt_is_held_not_typed() {
        let at = |waiting: bool| OoTab {
            task_id: "task-a".into(),
            worktree_id: "wt-web".into(),
            key: member_key("wt-web"),
            tab: 12,
            root: PathBuf::from("/w/web"),
            name: "web".into(),
            repo_named: true,
            idle: false,
            waiting,
        };
        let to = Target {
            task_id: "task-a".into(),
            worktree_id: "wt-web".into(),
            tab_id: Some("12".into()),
        };
        let typed = Mutex::new(Vec::new());
        let typer = |_: &OoTab, line: &str| {
            typed.lock().unwrap().push(line.to_string());
            Typed::Sent
        };
        assert_eq!(deliver_to(true, &to, Some(&at(true)), "x", &typer), Delivery::Held);
        assert!(typed.lock().unwrap().is_empty(), "typed at a prompt");
        assert_eq!(deliver_to(true, &to, Some(&at(false)), "x", &typer), Delivery::Delivered);
        assert_eq!(*typed.lock().unwrap(), ["x"]);
    }

    #[test]
    fn only_a_live_agent_at_a_prompt_counts_as_waiting() {
        let panes = vec![pane(
            "wt-web",
            "web",
            Some(1),
            vec![
                tab(1, Some(AgentState::Waiting)),
                tab(2, Some(AgentState::Running)),
                TabFacts {
                    live: false,
                    ..tab(3, Some(AgentState::Waiting))
                },
            ],
        )];
        let snap = build_snapshot(true, vec![alpha()], &panes, &|_| true);
        assert!(snap.tabs["1"].waiting);
        assert!(!snap.tabs["2"].waiting);
        // A stale prompt on a dead tab holds nothing forever.
        assert!(!snap.tabs["3"].waiting);
    }

    #[test]
    fn typing_maps_a_shell_in_the_foreground_to_not_running() {
        use crate::tmux::AgentTyping as A;
        assert_eq!(typed_from(A::Sent), Typed::Sent);
        assert_eq!(typed_from(A::NotAgent), Typed::NotRunning);
        assert_eq!(typed_from(A::Unknown), Typed::NoEvidence);
        assert_eq!(typed_from(A::Failed), Typed::Failed);
    }

    #[test]
    fn a_helpers_prompt_is_typed_only_into_its_running_cli() {
        use crate::tmux::AgentTyping as A;
        let no_wait = Duration::ZERO;
        // Up and not at a prompt: typed.
        let typed = Mutex::new(0);
        let out = helper_prompt_outcome(|| true, || false, no_wait, || {
            *typed.lock().unwrap() += 1;
            A::Sent
        });
        assert_eq!(out, HelperPrompt::Typed);
        assert_eq!(*typed.lock().unwrap(), 1);
        // Its CLI never came up, or a shell leads its pane: nothing typed,
        // and the request says the helper exited.
        let out = helper_prompt_outcome(|| false, || false, no_wait, || unreachable!());
        assert_eq!(out, HelperPrompt::Exited);
        let out = helper_prompt_outcome(|| true, || false, no_wait, || A::NotAgent);
        assert_eq!(out, HelperPrompt::Exited);
        // tmux didn't answer: nothing typed, nothing claimed.
        let out = helper_prompt_outcome(|| true, || false, no_wait, || A::Unknown);
        assert_eq!(out, HelperPrompt::NotTyped);
        // At a prompt: waits for it to be answered first.
        let polls = Mutex::new(0);
        let out = helper_prompt_outcome(
            || true,
            || {
                let mut n = polls.lock().unwrap();
                *n += 1;
                *n < 3
            },
            no_wait,
            || A::Sent,
        );
        assert_eq!(out, HelperPrompt::Typed);
        assert_eq!(*polls.lock().unwrap(), 3);
    }

    #[test]
    fn launch_env_has_oo_vars_for_task_and_plain_worktree_agents_only() {
        // A task member's agent and the coordinator get an identity.
        let oo_scope = |key: &str, excluded: bool| {
            crate::workspace::plain_scope::oo_scope_for(key, excluded, |k| k == "app/plain")
        };
        assert_eq!(
            oo_scope(&member_key("wt-api"), false),
            Some(("task-a".into(), "wt-api".into()))
        );
        assert_eq!(
            oo_scope(&a2a_broker::coordinator_pane_key("task-a"), false),
            Some(("task-a".into(), a2a_broker::COORDINATOR_TENANT.into()))
        );
        // A factory stage agent does not, nor a review chat, nor main.
        assert_eq!(oo_scope(&member_key("wt-api"), true), None);
        let stage = FirstTurn::Stage {
            prompt: "p".into(),
            flags: Vec::new(),
            unattended: None,
            link: None,
        };
        let review = FirstTurn::Review(crate::review_overview::ReviewFollowup::new(
            &crate::review_overview::ReviewPreferences::default(),
            "report",
            &[],
            &[],
        ));
        assert!(first_turn_excludes_oo(Some(&stage)));
        assert!(first_turn_excludes_oo(Some(&review)));
        assert!(!first_turn_excludes_oo(Some(&FirstTurn::Brief("b".into()))));
        assert!(!first_turn_excludes_oo(None));
        assert_eq!(oo_scope("wt-plain-123", false), None);
        assert_eq!(oo_scope("main:api", false), None);
        // An active plain worktree's agent acts for the worktree's own scope.
        assert_eq!(
            oo_scope("app/plain", false),
            Some(("worktree:app/plain".into(), "app/plain".into()))
        );
        assert_eq!(oo_scope("app/plain", true), None);

        let dir = Path::new("/data/oo-hub/dev");
        let exe = Path::new("/Apps/openOrchestra.app/Contents/MacOS");
        let path = std::env::join_paths(["/usr/bin", "/bin"]).unwrap();
        let env: HashMap<String, String> = oo_env(dir, Path::new("tab-file"), Some(exe), Some(&path))
            .into_iter()
            .collect();
        assert_eq!(env["HARNESS_OO_DIR"], dir.to_string_lossy());
        assert_eq!(env["HARNESS_OO_TOKEN_FILE"], "tab-file");
        assert!(!env.contains_key("HARNESS_OO_TOKEN"));
        assert_eq!(
            PathBuf::from(&env["HARNESS_OO_BIN"]),
            exe.join(format!("oo{}", std::env::consts::EXE_SUFFIX))
        );
        let parts: Vec<PathBuf> = std::env::split_paths(&env["PATH"]).collect();
        assert_eq!(
            parts,
            vec![
                exe.to_path_buf(),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin")
            ]
        );
        // Already on PATH: moved to the front, not doubled.
        let again = std::env::join_paths([exe, Path::new("/bin")]).unwrap();
        let env: HashMap<String, String> = oo_env(dir, Path::new("tab-file"), Some(exe), Some(&again))
            .into_iter()
            .collect();
        assert_eq!(std::env::split_paths(&env["PATH"]).count(), 2);
        // With tmux the session carries it; without, the agent's command
        // line does, so `oo` still reaches the hub (which then answers that
        // delivery needs tmux).
        let pairs = vec![("HARNESS_OO_TOKEN_FILE".to_string(), "tab-file".to_string())];
        assert_eq!(
            place_oo_env(true, pairs.clone()),
            (Vec::new(), pairs.clone())
        );
        assert_eq!(place_oo_env(false, pairs.clone()), (Vec::new(), pairs));
        // The hub folder is this flavour's own.
        let hub = hub_dir(Path::new("/home/u/.openorchestra"));
        assert!(hub.starts_with("/home/u/.openorchestra/oo-hub"));
        assert_ne!(
            hub.file_name().unwrap(),
            if cfg!(debug_assertions) {
                "release"
            } else {
                "dev"
            }
        );
    }

    #[test]
    fn closing_a_tab_revokes_its_token() {
        let r = rig();
        let api = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        let web = r.hub.mint(agent_id("task-a", "wt-web", "8")).unwrap();
        r.refresh(&[
            pane("wt-api", "api", Some(3), vec![tab(3, None)]),
            pane("wt-web", "web", Some(8), vec![tab(8, None)]),
        ]);
        let (s, v) = post(&r.hub, &api, "/v1/agents", serde_json::json!({}));
        assert_eq!(s, 200, "{v}");
        revoke_closed_tab(&r.hub, "3");
        let (s, _) = post(&r.hub, &api, "/v1/agents", serde_json::json!({}));
        assert_eq!(s, 401);
        // The other tab's token still works.
        let (s, _) = post(&r.hub, &web, "/v1/agents", serde_json::json!({}));
        assert_eq!(s, 200);
    }

    fn request(
        id: &str,
        from_task: &str,
        to_task: &str,
        to_wt: &str,
        state: ::oo_hub::RequestState,
    ) -> ::oo_hub::Request {
        ::oo_hub::Request {
            task_created_at: "1".into(),
            id: id.into(),
            kind: ::oo_hub::RequestKind::Ask,
            from: agent_id(from_task, a2a_broker::COORDINATOR_TENANT, "1"),
            from_name: "coordinator".into(),
            from_task_name: "Alpha".into(),
            task_id: to_task.into(),
            task_name: "Alpha".into(),
            worktree_id: to_wt.into(),
            repo: "api".into(),
            tab_id: None,
            to_name: "api".into(),
            text: "do it".into(),
            agent_kind: None,
            created_ms: 0,
            expires_ms: 0,
            state,
            reply: None,
            reason: None,
            idle_since_ms: None,
            finished_ms: None,
        }
    }

    #[test]
    fn connector_rows_come_from_the_tasks_own_requests() {
        use ::oo_hub::RequestState as S;
        let reqs = vec![
            request("q1", "task-a", "task-a", "wt-api", S::Pending),
            request("q2", "task-a", "task-a", "wt-web", S::Queued),
            request("q3", "task-a", "task-a", "wt-api", S::Answered),
            request("q4", "task-a", "task-a", "wt-web", S::IdleNoReply),
            request("q5", "task-a", "task-a", "wt-web", S::Expired),
            request("q6", "task-a", "task-a", "wt-web", S::AwaitingApproval),
            // Another task's agent spawning a helper here: not between this
            // task's agents.
            request("q7", "task-b", "task-a", "wt-api", S::Pending),
        ];
        let rows = oo_link_rows(&reqs);
        let row = |id: &str, wt: &str, st: &str| (id.to_string(), wt.to_string(), st.to_string());
        assert_eq!(
            rows,
            vec![
                row("q1", "wt-api", "working"),
                row("q2", "wt-web", "working"),
                row("q3", "wt-api", "completed"),
                row("q4", "wt-web", "failed"),
                row("q5", "wt-web", "failed"),
                row("q6", "wt-web", "working"),
            ]
        );
        // The sidebar's rules then hold: in flight counts, an answer
        // travels back up.
        use crate::workspace::ui::sidebar::links;
        assert_eq!(
            rows.iter()
                .filter(|(_, t, s)| links::is_in_flight_delegation(t, s))
                .count(),
            3
        );
    }

    #[test]
    fn a_hub_token_opens_its_tasks_broker_until_its_tab_closes() {
        use super::super::a2a::{OoTokenSlot, broker_token_check, start_task_broker};
        let r = rig();
        let mine = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        let other = r.hub.mint(agent_id("task-b", "wt-api", "9")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let member = |repo: &str| worktrees::TaskMember {
            repo: repo.into(),
            worktree_id: format!("wt-{repo}"),
            path: PathBuf::from(format!("/wt/{repo}")),
            branch: "feat/x".into(),
        };
        let task = worktrees::Task {
            id: "task-a".into(),
            name: "alpha".into(),
            slug: "alpha".into(),
            home_repo: "api".into(),
            members: vec![member("api"), member("web")],
            agent_kind: Default::default(),
            created_at: "t".into(),
            archived: false,
            archived_at: None,
        };
        let slot = OoTokenSlot::default();
        let (inbox_tx, _inbox_rx) = crossbeam_channel::unbounded();
        let broker = start_task_broker(
            &task,
            tmp.path(),
            broker_token_check(&slot, "task-a"),
            inbox_tx,
        )
        .unwrap();
        let card = |token: &str| {
            use std::io::{BufRead, BufReader, Write};
            let mut s = std::net::TcpStream::connect(broker.addr).unwrap();
            write!(
                s,
                "GET /.well-known/agent-card.json HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\r\n", broker.addr
            )
            .unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            line
        };
        // Started before the hub: nobody gets in.
        assert!(card(&mine).contains(" 401 "));
        // The hub's own check, as `oo_start` sets it.
        *slot.write().unwrap() = Some(r.hub.resolver());
        assert!(card(&mine).contains(" 200 "));
        assert!(card(&other).contains(" 401 "), "another task's token");
        // The broker knows which member holds a token: a task sent to web
        // is finished by web's agent only.
        let web = r.hub.mint(agent_id("task-a", "wt-web", "4")).unwrap();
        let form = |token: &str, path: &str, body: &str| {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(broker.addr).unwrap();
            write!(
                s,
                "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
                broker.addr, body.len()
            )
            .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let sent = form(&mine, "/t/wt-web/send", "text=check");
        let json: serde_json::Value =
            serde_json::from_str(sent.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let id = json["result"]["id"].as_str().unwrap().to_string();
        let done = format!("a2a_task_id={id}&summary=ok");
        assert!(form(&mine, "/v1/complete", &done).starts_with("HTTP/1.1 403"));
        assert!(form(&web, "/v1/complete", &done).starts_with("HTTP/1.1 200"));
        revoke_closed_tab(&r.hub, "3");
        assert!(card(&mine).contains(" 401 "), "a closed tab's token");
        broker.shutdown();
    }

    #[test]
    fn a_token_minted_while_panes_restore_survives_the_retain() {
        // The hub starts before the restore: an agent the restore launches
        // fresh (tab 5) is minted then; the retain that follows keeps it
        // because it is open, keeps a live session's (8), and drops a tab
        // that died while the app was down (6).
        let r = rig();
        let fresh = r.hub.mint(agent_id("task-a", "wt-api", "5")).unwrap();
        let live = r.hub.mint(agent_id("task-a", "wt-web", "8")).unwrap();
        let dead = r.hub.mint(agent_id("task-a", "wt-web", "6")).unwrap();
        let sessions = [crate::tmux::session_name(&member_key("wt-web"), 8)];
        let keep: Vec<String> = tabs_to_keep(&sessions, &[5])
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        r.hub.retain_tabs(&keep);
        assert!(r.hub.resolve(&fresh).is_some());
        assert!(r.hub.resolve(&live).is_some());
        assert!(r.hub.resolve(&dead).is_none());
    }

    #[test]
    fn restart_keeps_tabs_open_now_and_in_live_sessions() {
        assert_eq!(
            session_tab_id(&crate::tmux::session_name(&member_key("wt-web"), 8)),
            Some(8)
        );
        assert_eq!(session_tab_id("harness_main-api_42"), Some(42));
        assert_eq!(session_tab_id("harness_task-x_"), None);
        assert_eq!(session_tab_id("my-own-session_3"), None);
        assert_eq!(session_tab_id("harness_task-x_1a"), None);
        // Whatever panes.json says: tab 8 lives in tmux, 14 is open now;
        // anything else (5, whose record another build may have written)
        // goes.
        let keep = tabs_to_keep(
            &[
                crate::tmux::session_name(&member_key("wt-web"), 8),
                "work".to_string(),
                crate::tmux::session_name(&member_key("wt-api"), 14),
            ],
            &[14],
        );
        assert_eq!(keep, vec![14, 8]);
    }

    fn helper_tab(id: u64, hub_tab: &str, label: &str) -> TabFacts {
        TabFacts {
            hub_tab: hub_tab.into(),
            kind: "codex".into(),
            helper: Some(HelperFacts {
                label: label.into(),
                of_name: "api".into(),
            }),
            ..tab(id, Some(AgentState::Running))
        }
    }

    #[test]
    fn no_helper_opens_in_a_task_or_worktree_being_ended() {
        use super::super::lifecycle::EndKind;
        let mut ending = HashMap::new();
        assert!(!scope_is_ending(&ending, "task-a"));
        ending.insert("task-a".to_string(), EndKind::Archive);
        ending.insert("app/x".to_string(), EndKind::Delete);
        assert!(scope_is_ending(&ending, "task-a"));
        assert!(scope_is_ending(&ending, "worktree:app/x"));
        assert!(!scope_is_ending(&ending, "task-b"));
        assert!(!scope_is_ending(&ending, "worktree:app/y"));
    }

    #[test]
    fn a_running_helper_in_a_stopped_pane_is_busy_not_idle() {
        let mut web = pane(
            "wt-web",
            "web",
            Some(8),
            vec![
                tab(8, Some(AgentState::Running)),
                helper_tab(20, "oo-helper-1", "codex helper"),
            ],
        );
        web.stopped = true;
        let snap = build_snapshot(true, vec![alpha()], &[web], &|_| true);
        let busy = |tab: &str| {
            snap.agents["task-a"]
                .iter()
                .find(|a| a.tab_id == tab)
                .unwrap()
                .busy
        };
        // The main agent is gone; its helper keeps working.
        assert!(!busy("8"));
        assert!(snap.tabs["8"].idle);
        assert!(busy("oo-helper-1"));
        assert!(!snap.tabs["oo-helper-1"].idle);
    }

    #[test]
    fn helper_label_defaults_to_kind_helper() {
        assert_eq!(helper_tab_title("", "codex"), "codex helper");
        assert_eq!(helper_tab_title("  ", "pi"), "pi helper");
        assert_eq!(helper_tab_title("reviewer", "codex"), "reviewer");
        let mark = HelperMark {
            hub_tab: "oo-helper-1".into(),
            label: "codex helper".into(),
            helper_of: ("task-a".into(), "3".into()),
            of_name: "api".into(),
            prompt_file: None,
        };
        assert_eq!(helper_tab_tooltip(&mark), "helper of api");

        // A helper is listed by its label, says whose it is, takes no repo
        // name or queued asks, and counts toward its task's cap.
        let web = pane(
            "wt-web",
            "web",
            Some(8),
            vec![
                tab(8, Some(AgentState::Running)),
                helper_tab(20, "oo-helper-1", "codex helper"),
            ],
        );
        let snap = build_snapshot(true, vec![alpha()], &[web], &|_| true);
        let helper = snap.agents["task-a"]
            .iter()
            .find(|a| a.tab_id == "oo-helper-1")
            .unwrap();
        assert_eq!(helper.name, "codex helper");
        assert_eq!(helper.helper_of.as_deref(), Some("api"));
        assert_eq!(snap.live_helpers["task-a"], 1);
        assert_eq!(snap.routes[0].2, vec!["8".to_string()]);
        assert!(!snap.tabs["oo-helper-1"].repo_named);

        // Marks come back from the record by tab id, and a pane saves the
        // marks of its own tabs only.
        let mut state = crate::panes_state::PanesState::default();
        let mut wp = crate::panes_state::WorktreePanes::default();
        wp.helpers.insert(20, mark.clone());
        state.worktrees.insert("k".into(), wp);
        let marked = helpers_in(&state);
        assert_eq!(marked.get(&20), Some(&mark));
        let recorded = state.worktrees["k"].helpers.clone();
        let saved = pane_helpers(&[8, 20], &HashMap::new(), Some(&recorded));
        assert_eq!(saved.keys().copied().collect::<Vec<_>>(), vec![20]);
        assert!(pane_helpers(&[8], &marked, Some(&recorded)).is_empty());

        // A prompt too long for one line goes to a file it points at.
        let file = Path::new("/d/tasks/alpha/a2a/helpers/r1.md");
        assert_eq!(helper_turn("do it", file), ("do it".to_string(), false));
        let (turn, to_file) = helper_turn(&"x".repeat(MAX_INLINE_PROMPT + 1), file);
        assert!(to_file && turn.contains("r1.md"), "{turn}");
    }

    #[test]
    fn allowed_spawn_opens_a_helper_through_the_ui_channel() {
        use futures::StreamExt as _;
        let mut r = rig();
        let api = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        let panes = |extra: Vec<TabFacts>| {
            let mut web = vec![tab(8, Some(AgentState::Running))];
            web.extend(extra);
            vec![
                pane(
                    "wt-api",
                    "api",
                    Some(3),
                    vec![tab(3, Some(AgentState::Running))],
                ),
                pane("wt-web", "web", Some(8), web),
            ]
        };
        r.refresh(&panes(Vec::new()));
        let (s, v) = post(
            &r.hub,
            &api,
            "/v1/spawn",
            serde_json::json!({"kind": "codex", "repo": "web", "text": "add a test"}),
        );
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["state"], "awaiting_approval");
        let card = r.hub.pending_spawns().pop().unwrap();
        assert_eq!(card.label, "codex helper");

        // The user allows it: answered off the UI thread, as the app does.
        let hub = r.hub.hub();
        let id = card.id.clone();
        let answer = std::thread::spawn(move || hub.answer_spawn(&id, SpawnAnswer::AllowOnce));
        // The UI thread opens the tab: mints the helper's token, refreshes
        // the view, then answers the hub thread waiting on it.
        let open = futures::executor::block_on(r.helpers.next()).unwrap();
        assert_eq!(open.req.id, card.id);
        assert!(open.hub_tab.starts_with("oo-helper-"));
        let helper = r
            .hub
            .mint(Identity {
                task_id: "task-a".into(),
                worktree_id: "wt-web".into(),
                tab_id: open.hub_tab.clone(),
                role: Role::Helper {
                    of_tab: "3".into(),
                    of_task: "task-a".into(),
                },
            })
            .unwrap();
        r.refresh(&panes(vec![helper_tab(20, &open.hub_tab, &open.req.label)]));
        open.done.send(Ok(())).unwrap();
        answer.join().unwrap().unwrap();

        assert_eq!(r.host.live_helpers("task-a"), 1);
        let req = r.hub.request(&card.id).unwrap();
        assert_eq!(req.tab_id.as_deref(), Some(open.hub_tab.as_str()));
        let typed = r.term.typed.lock().unwrap().clone();
        assert!(
            typed.contains(&(
                "3".to_string(),
                "[oo] codex helper (codex) joined Alpha/web and shares the folder; reply comes to this terminal".to_string()
            )),
            "{typed:?}"
        );
        // The helper answers its caller; it may not spawn.
        let (s, _) = post(
            &r.hub,
            &helper,
            "/v1/reply",
            serde_json::json!({"id": card.id, "text": "added"}),
        );
        assert_eq!(s, 200);
        let (s, _) = post(
            &r.hub,
            &helper,
            "/v1/spawn",
            serde_json::json!({"kind": "codex", "text": "more"}),
        );
        assert_eq!(s, 403);
        // Closing the helper frees the slot.
        revoke_closed_tab(&r.hub, &open.hub_tab);
        r.refresh(&panes(vec![helper_tab(20, &open.hub_tab, &open.req.label)]));
        assert_eq!(r.host.live_helpers("task-a"), 0);
    }

    #[test]
    fn open_helper_gives_up_when_the_ui_does_not_answer() {
        let (_term, typer) = fake_term();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (htx, mut hrx) = futures::channel::mpsc::unbounded();
        let mut host = HarnessHost::new(typer, tx, htx);
        host.helper_wait = Duration::from_millis(50);
        let req = SpawnRequest {
            id: "r1".into(),
            from: agent_id("task-a", "wt-api", "3"),
            from_name: "api".into(),
            from_task_name: "Alpha".into(),
            kind: "codex".into(),
            task_id: "task-a".into(),
            task_name: "Alpha".into(),
            worktree_id: "wt-web".into(),
            repo: "web".into(),
            label: "codex helper".into(),
            message: "m".into(),
        };
        // No tmux: refused before the UI is asked.
        assert_eq!(
            host.open_helper(&req, "oo-helper-1"),
            Err(NEEDS_TMUX.to_string())
        );
        host.set_snapshot(OoSnapshot {
            has_tmux: true,
            ..OoSnapshot::default()
        });
        assert_eq!(
            host.open_helper(&req, "oo-helper-1"),
            Err("the app did not open it in time".to_string())
        );
        // The UI, late, finds no one waiting (and closes what it opened).
        let late = hrx.try_recv().unwrap();
        assert!(late.done.try_send(Ok(())).is_err());
        // A rendezvous: an answer only lands while the hub thread waits, so
        // the UI knows at once when nobody will take its tab.
        let (done, answer) = crossbeam_channel::bounded::<Result<(), String>>(0);
        assert!(done.try_send(Ok(())).is_err(), "nobody waiting");
        drop(answer);
        // The UI says it could not open it: that is the reason given.
        let host = Arc::new(host);
        let h = host.clone();
        let asked = std::thread::spawn(move || h.open_helper(&req, "oo-helper-2"));
        let open = futures::executor::block_on(futures::StreamExt::next(&mut hrx)).unwrap();
        open.done
            .send(Err("pi is not one of your agents".into()))
            .unwrap();
        assert_eq!(
            asked.join().unwrap(),
            Err("pi is not one of your agents".to_string())
        );
    }

    #[test]
    fn only_live_helpers_count_toward_the_cap() {
        let with = |helper: TabFacts, stopped: bool| {
            let web = PaneFacts {
                stopped,
                ..pane(
                    "wt-web",
                    "web",
                    Some(8),
                    vec![tab(8, Some(AgentState::Running)), helper],
                )
            };
            build_snapshot(true, vec![alpha()], &[web], &|_| true)
                .live_helpers
                .get("task-a")
                .copied()
                .unwrap_or(0)
        };
        let running = helper_tab(20, "oo-helper-1", "codex helper");
        // Its agent exited (the tab is a shell now): the slot is free.
        let exited = TabFacts {
            live: false,
            ..helper_tab(20, "oo-helper-1", "codex helper")
        };
        assert_eq!(with(running.clone(), false), 1);
        assert_eq!(with(exited, false), 0);
        // A pane shown STOPPED (its main agent quit) still runs the helper.
        assert_eq!(with(running, true), 1);
    }

    #[test]
    fn a_helper_is_never_its_panes_agent_of_record() {
        let mark = HelperMark {
            hub_tab: "oo-helper-1".into(),
            label: "codex helper".into(),
            helper_of: ("task-a".into(), "3".into()),
            of_name: "api".into(),
            prompt_file: None,
        };
        let helpers: HashMap<u64, HelperMark> = [(20, mark)].into_iter().collect();
        // The main agent and a helper: the main agent's kind.
        assert_eq!(
            agent_of_record(
                &[
                    (20, Some(AgentKind::Codex)),
                    (8, Some(AgentKind::ClaudeCode))
                ],
                &helpers,
                None
            ),
            Some(AgentKind::ClaudeCode)
        );
        // Only a helper (the main agent's tab was closed): the record's
        // kind stays, and a helper's kind never becomes it.
        assert_eq!(
            agent_of_record(
                &[(20, Some(AgentKind::Codex))],
                &helpers,
                Some(AgentKind::Pi)
            ),
            Some(AgentKind::Pi)
        );
        assert_eq!(
            agent_of_record(&[(20, Some(AgentKind::Codex))], &helpers, None),
            None
        );

        // A running helper does not hide a dead main agent.
        let key = member_key("wt-web");
        let row = |id: u64, current: &str| crate::tmux::PaneInfo {
            session: crate::tmux::session_name(&key, id),
            current: current.into(),
            agent_session: true,
            launch_running: false,
        };
        let panes = vec![row(8, "zsh"), row(20, "codex")];
        let expected = vec![key.clone()];
        assert!(crate::tmux::missing_agent_keys(&expected, &panes).is_empty());
        let main_only = without_helper_sessions(panes, &helpers);
        assert_eq!(main_only.len(), 1);
        assert!(crate::tmux::missing_agent_keys(&expected, &main_only).contains(&key));
    }

    #[test]
    fn answering_a_spawn_never_waits_on_the_callers_thread() {
        use futures::StreamExt as _;
        let mut r = rig();
        let api = r.hub.mint(agent_id("task-a", "wt-api", "3")).unwrap();
        r.refresh(&[pane(
            "wt-api",
            "api",
            Some(3),
            vec![tab(3, Some(AgentState::Running))],
        )]);
        let (_, v) = post(
            &r.hub,
            &api,
            "/v1/spawn",
            serde_json::json!({"kind": "codex", "text": "add a test"}),
        );
        let id = v["id"].as_str().unwrap().to_string();
        // Allowing opens the helper, which waits on the UI; the answer
        // must come back without the caller's thread waiting for that.
        let started = std::time::Instant::now();
        let mut answered = answer_off_pool(r.hub.hub(), id.clone(), SpawnAnswer::AllowOnce);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(answered.try_recv(), Ok(None)), "still opening");
        // The UI answers the open; then the result arrives.
        let open = futures::executor::block_on(r.helpers.next()).unwrap();
        open.done
            .send(Err("pi is not one of your agents".into()))
            .unwrap();
        assert_eq!(futures::executor::block_on(answered), Ok(Ok(())));
        assert_eq!(
            r.hub.request(&id).unwrap().state,
            ::oo_hub::RequestState::Denied
        );
    }
}
