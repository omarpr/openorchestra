//! The hub behind the `oo` command: lets agents in an openOrchestra task list
//! each other, ask one another and get the reply, and (with the user's yes)
//! bring a helper agent into any active task.
//!
//! One hub per app process. It holds per-agent tokens (persisted, private),
//! requests and their lifecycle, the spawn policy and the audit trail, and
//! serves a localhost HTTP API ([`HubHandle::url`], also written to
//! `<dir>/hub.json`). Anything that touches tabs goes through [`HubHost`],
//! which the app implements.
//!
//! See `docs/superpowers/specs/2026-12-04-oo-agent-collaboration-cli-design.md`.
//!
//! # Threading contract for [`HubHost`]
//!
//! The hub calls the host from its HTTP threads *and* from whichever thread
//! calls [`Hub::answer_spawn`], [`Hub::tick`] or [`Hub::flush_queued`],
//! never while holding a hub lock, with three exceptions: every
//! [`HubHost::deliver`] runs under the hub's send lock (so lines held for an
//! agent at a prompt keep their order), [`Hub::flush_queued`] also holds its
//! flush lock across it, and a spawn holds the spawn lock across
//! [`HubHost::open_helper`]. Otherwise the host may call back into the hub
//! from inside any method (an approval card answered at once is fine), but
//! `deliver` must not call into the hub at all and `open_helper` must not
//! answer a spawn card. A host whose methods block
//! on the UI thread must not be driven by `answer_spawn`/`tick` *from* the
//! UI thread, or it deadlocks.

mod http;
mod policy;
mod requests;
mod scope;
mod tokens;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use http::{on_accept_error, AcceptFlow};
pub use policy::{SpawnAnswer, SpawnDecision};
pub use requests::{Request, RequestKind, RequestState};
pub use scope::{
    audit_path, scope_noun, scope_worktree_id, worktree_scope_id, worktree_state_dir,
    WORKTREE_SCOPE_PREFIX,
};
pub use tokens::{Identity, Role, TokenStore};

use policy::Policy;
use requests::Requests;

// ------------------------------------------------------------------ host

/// An agent tab, as `oo agents` shows it. `name` is how others address it:
/// the repo name for a member's agent, the label for a helper. The host keeps
/// names unique within a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub kind: String,
    pub repo: String,
    pub tab_id: String,
    pub worktree_id: String,
    pub busy: bool,
    /// The caller's name, for a helper.
    pub helper_of: Option<String>,
}

/// One folder of a task: its repo name and worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskMember {
    pub repo: String,
    pub worktree_id: String,
}

/// An active task a spawn can target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    #[serde(default)]
    pub created_at: String,
    pub name: String,
    pub slug: String,
    pub task_id: String,
    /// Repo names, home repo first (what `oo tasks` shows).
    pub repos: Vec<String>,
    /// The same folders with their worktree ids, home first. The hub needs
    /// them to address a repo with no agent running and to place helpers.
    pub members: Vec<TaskMember>,
}

/// Where to type a line. `tab_id: None` means "the member's agent", which the
/// host queues until an agent opens there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub task_id: String,
    pub worktree_id: String,
    pub tab_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// Held until an agent opens in that folder.
    Queued,
    /// Couldn't be delivered (closed or dead agent, no tmux); the message
    /// says why and is shown to the asker.
    Unavailable(String),
    /// The agent is showing a prompt (a permission dialog, say): nothing
    /// was typed, so the line can't be taken as an answer to it. The hub
    /// keeps the line and tries again on [`Hub::tick`].
    Held,
}

/// Most lines held for one agent at a prompt; past it the oldest is
/// dropped, so a prompt nobody answers can't grow the hub without bound.
pub const MAX_HELD_LINES: usize = 32;

/// What a helper's request says when the helper's CLI exited before its
/// first prompt could be typed in.
pub const HELPER_EXITED: &str = "The helper exited before it got the request.";

/// A line for an agent at a prompt, waiting to be typed.
#[derive(Debug, Clone)]
struct HeldLine {
    to: Target,
    line: String,
    /// The ask it carries: not typed once that ask is no longer open.
    ask: Option<String>,
}

/// A spawn the user is asked about (and, once allowed, the helper to open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub id: String,
    pub from: Identity,
    /// The caller's agent name and task name, for the card and the prompt.
    pub from_name: String,
    pub from_task_name: String,
    /// Agent kind to open (one of the user's agents).
    pub kind: String,
    pub task_id: String,
    pub task_name: String,
    pub worktree_id: String,
    pub repo: String,
    pub label: String,
    /// The caller's request text (flattened to one line).
    pub message: String,
}

/// The app side of the hub: everything that touches tabs.
pub trait HubHost: Send + Sync {
    /// Agent tabs in a task (members' agents and helpers).
    fn agents(&self, task_id: &str) -> Vec<AgentInfo>;
    /// Active (not archived) tasks.
    fn tasks(&self) -> Vec<TaskInfo>;
    /// Type one line into an agent tab.
    ///
    /// Must not call [`Hub::flush_queued`] (a flush holds its lock across
    /// this call).
    fn deliver(&self, to: &Target, line: &str) -> Delivery;
    /// Show the approval card; the answer comes back via [`Hub::answer_spawn`].
    fn request_spawn(&self, req: &SpawnRequest);
    /// Open the allowed helper as tab `helper_tab_id`, with the user's
    /// configured command for `req.kind` and the prompt from
    /// [`helper_opening_prompt`]. Its token must be minted with
    /// `Role::Helper { of_tab: req.from.tab_id, of_task: req.from.task_id }`.
    ///
    /// Returns once the helper counts in [`live_helpers`](Self::live_helpers)
    /// (the hub's cap check relies on it), and must not answer a spawn card
    /// from inside (the hub holds its spawn lock across this call).
    fn open_helper(&self, req: &SpawnRequest, helper_tab_id: &str) -> Result<(), String>;
    /// Helpers alive in a task (counted where they run).
    fn live_helpers(&self, task_id: &str) -> usize;
    /// The agent in this tab is Idle (or gone).
    fn agent_idle(&self, tab_id: &str) -> bool;
}

/// A shareable token check: the identity behind a token, if it is live.
pub type TokenResolver = Arc<dyn Fn(&str) -> Option<Identity> + Send + Sync>;

/// Milliseconds since the epoch; injectable so expiry and grace are testable.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

pub struct HubConfig {
    /// Longest an ask/spawn/wait call blocks (90 s).
    pub long_poll: Duration,
    /// How long a target may sit Idle without replying before the asker is
    /// told (2 min).
    pub idle_grace: Duration,
    /// Request lifetime when the caller gives none (30 min).
    pub default_timeout_min: u64,
    /// Live helpers per target task (3).
    pub max_helpers: usize,
    pub clock: Arc<dyn Clock>,
    /// Connections served at once (64); past it the hub answers 503.
    pub max_connections: usize,
    /// Total time a client has to send its request line, headers and body
    /// (10 s), however slowly it drips them.
    pub request_deadline: Duration,
}

impl Default for HubConfig {
    fn default() -> Self {
        HubConfig {
            long_poll: Duration::from_secs(90),
            idle_grace: Duration::from_secs(120),
            default_timeout_min: 30,
            max_helpers: 3,
            clock: Arc::new(SystemClock),
            max_connections: 64,
            request_deadline: Duration::from_secs(10),
        }
    }
}

/// Longest `--timeout` accepted, in minutes (a day).
const MAX_TIMEOUT_MIN: u64 = 24 * 60;
/// Longest message accepted, in characters.
const MAX_TEXT: usize = 16 * 1024;
/// How long a finished request can still be waited on.
const KEEP_FINISHED: Duration = Duration::from_secs(60 * 60);
/// Most characters of a message kept in the audit log.
const AUDIT_PREVIEW: usize = 500;
/// Asks one tab may have waiting for a reply at once.
pub const MAX_OPEN_ASKS: usize = 8;
/// Spawn cards one tab may have waiting for the user at once.
pub const MAX_CARDS: usize = 2;
/// Longest agent kind, and longest helper label.
const MAX_KIND: usize = 24;
const MAX_LABEL: usize = 40;
/// Labels that would read as someone else in a delivered line.
const RESERVED_LABELS: [&str; 4] = ["user", "you", "openorchestra", "coordinator"];
/// How often a waiting long-poll checks that its client is still there.
const GONE_POLL: Duration = Duration::from_millis(250);
const REQUESTS_FILE: &str = "requests.json";
const HUB_FILE: &str = "hub.json";

// ------------------------------------------------------------------ lines

/// One line, safe to type into a terminal: line breaks become one space,
/// other control and invisible formatting characters are dropped.
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_break = false;
    for c in s.chars() {
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{85}') {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
            continue;
        }
        in_break = false;
        if c == '\t' {
            out.push(' ');
        } else if c.is_control() || is_invisible_format(c) {
            continue;
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Unicode general category Cf (format characters), plus U+180E (Mongolian
/// vowel separator, Cf until Unicode 6.3) and the Hangul fillers: invisible
/// characters that can hide or reorder text in a terminal. ZWJ goes too;
/// joined emoji degrade to their parts, which is harmless here.
fn is_invisible_format(c: char) -> bool {
    matches!(c,
        '\u{AD}'
        | '\u{600}'..='\u{605}'
        | '\u{61C}'
        | '\u{6DD}'
        | '\u{70F}'
        | '\u{890}'..='\u{891}'
        | '\u{8E2}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}'
        | '\u{3164}'
        | '\u{FEFF}'
        | '\u{FFA0}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{110BD}'
        | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}')
}

/// Typed into the asked agent.
pub fn ask_line(sender: &str, task: &str, text: &str, id: &str) -> String {
    format!(
        "[oo] from {} ({}): {} (reply with: oo reply {} \"<answer>\")",
        one_line(sender),
        one_line(task),
        one_line(text),
        one_line(id)
    )
}

/// Typed into the asker when the reply arrives.
pub fn reply_line(sender: &str, id: &str, text: &str) -> String {
    format!(
        "[oo] reply from {} to {}: {}",
        one_line(sender),
        one_line(id),
        one_line(text)
    )
}

/// A helper's opening prompt. `folder` is where it works (the app knows the
/// path; the hub doesn't).
/// `task_id` is the hub task it joins (a task's, or a plain worktree's
/// scope, which it is told is a worktree), `task` its name.
pub fn helper_opening_prompt(
    caller: &str,
    task_id: &str,
    task: &str,
    folder: &str,
    id: &str,
    text: &str,
) -> String {
    format!(
        "You are a helper agent for {} in {} {}, working in {}. Another agent is working in this folder too: change only what you are asked to. When done, answer with: oo reply {} \"<answer>\". Request: {}",
        one_line(caller),
        scope_noun(task_id),
        one_line(task),
        one_line(folder),
        one_line(id),
        one_line(text)
    )
}

/// Typed into the caller when its helper starts.
pub fn helper_joined_line(label: &str, kind: &str, task: &str, repo: &str) -> String {
    format!(
        "[oo] {} ({}) joined {}/{} and shares the folder; reply comes to this terminal",
        one_line(label),
        one_line(kind),
        one_line(task),
        one_line(repo)
    )
}

/// Typed into the asker when the target went idle without replying.
pub fn idle_line(agent: &str) -> String {
    format!("[oo] {} went idle without replying", one_line(agent))
}

/// Shown to the asker (in the `ask` response) when a repo has no agent.
pub fn queued_notice(repo: &str) -> String {
    format!("queued until an agent opens in {}", one_line(repo))
}

/// Typed into the asker when an ask (or a spawned helper) never answered.
pub fn expired_line(id: &str, to: &str) -> String {
    format!(
        "[oo] request {} to {} expired without a reply",
        one_line(id),
        one_line(to)
    )
}

/// Typed into the caller when nobody answered its spawn card.
pub fn spawn_expired_line(id: &str) -> String {
    format!(
        "[oo] spawn request {} expired: the user didn't answer",
        one_line(id)
    )
}

/// Typed into the caller when a spawn was denied (by the user, the helper
/// cap at approval time, or a helper that failed to open).
pub fn denied_line(id: &str, reason: &str) -> String {
    format!(
        "[oo] spawn request {} was denied: {}",
        one_line(id),
        one_line(reason)
    )
}

// ------------------------------------------------------------------ errors + views

/// An HTTP API refusal. `code` is stable for the CLI's exit codes:
/// `bad_request` (400, usage), `unauthorized` (401, no identity),
/// `refused` (403, policy), `not_found` (404), `conflict` (409, request no
/// longer open / ambiguous name), `unavailable` (503, delivery impossible).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code,
            message: message.into(),
        }
    }
    fn bad_request(m: impl Into<String>) -> Self {
        Self::new(400, "bad_request", m)
    }
    fn refused(m: impl Into<String>) -> Self {
        Self::new(403, "refused", m)
    }
    fn not_found(m: impl Into<String>) -> Self {
        Self::new(404, "not_found", m)
    }
    fn conflict(m: impl Into<String>) -> Self {
        Self::new(409, "conflict", m)
    }
    fn unavailable(m: impl Into<String>) -> Self {
        Self::new(503, "unavailable", m)
    }
}

/// What ask/spawn/wait/reply return: `{id, state, reply?, reason?, notice?}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestView {
    pub id: String,
    pub state: RequestState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

impl RequestView {
    fn of(r: &Request) -> Self {
        RequestView {
            id: r.id.clone(),
            state: r.state,
            reply: r.reply.clone(),
            reason: r.reason.clone(),
            notice: (r.state == RequestState::Queued).then(|| queued_notice(&r.repo)),
        }
    }
}

/// Body of `/v1/spawn`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SpawnArgs {
    pub kind: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub text: String,
    #[serde(default)]
    pub timeout_min: Option<u64>,
}

// ------------------------------------------------------------------ hub

/// The hub's state. Reached through [`HubHandle`] (which derefs to it).
pub struct Hub {
    host: Arc<dyn HubHost>,
    config: HubConfig,
    data_dir: PathBuf,
    tokens: Mutex<TokenStore>,
    requests: Mutex<Requests>,
    /// Signalled on every request state change (paired with `requests`).
    changed: Condvar,
    policy: Mutex<Policy>,
    audit_lock: Mutex<()>,
    /// Serialises "check the helper cap, then open the helper", so
    /// concurrent spawns can't all see room for one more.
    spawn_lock: Mutex<()>,
    /// Orders `requests.json` writes, so the newest snapshot lands last.
    persist_lock: Mutex<()>,
    /// One [`Hub::flush_queued`] at a time, so a queued ask is typed once.
    flush_lock: Mutex<()>,
    /// Held across every [`HubHost::deliver`]: a line and the lines held
    /// before it for the same agent are typed in order.
    send_lock: Mutex<()>,
    /// Lines for agents showing a prompt, by hub tab id, oldest first.
    held: Mutex<HashMap<String, VecDeque<HeldLine>>>,
    shutting_down: AtomicBool,
    /// The hub's folder (`tokens.json`, `requests.json`, `hub.json`).
    dir: PathBuf,
    /// Random per start; in `hub.json`. `GET /v1/hello` proves knowledge of
    /// it (a hash with the client's challenge) without sending it.
    nonce: String,
}

/// What survives a restart besides tokens: open requests (asks, helpers,
/// cards awaiting approval) and the "always allow" choices.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    requests: Vec<Request>,
    #[serde(default)]
    grants: Vec<policy::SpawnGrant>,
}

/// A running hub: its address, and the server thread. Stops on drop.
pub struct HubHandle {
    hub: Arc<Hub>,
    addr: SocketAddr,
    join: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hub {
    /// Load tokens from `dir`, bind `127.0.0.1:0`, write `<dir>/hub.json`
    /// (`{"url": "http://127.0.0.1:<port>"}`) and serve. Audit lines go to
    /// [`audit_path`]: `<data_dir>/tasks/<slug>/a2a/audit.jsonl` for a task,
    /// the worktree's state folder for a plain worktree.
    pub fn start(dir: &Path, data_dir: &Path, host: Arc<dyn HubHost>) -> io::Result<HubHandle> {
        Self::start_with(dir, data_dir, host, HubConfig::default())
    }

    pub fn start_with(
        dir: &Path,
        data_dir: &Path,
        host: Arc<dyn HubHost>,
        config: HubConfig,
    ) -> io::Result<HubHandle> {
        let tokens = TokenStore::load(dir)?;
        let (requests, policy) = load_state(dir, config.clock.now_ms());
        let hub = Arc::new(Hub {
            host,
            config,
            data_dir: data_dir.to_path_buf(),
            tokens: Mutex::new(tokens),
            requests: Mutex::new(requests),
            changed: Condvar::new(),
            policy: Mutex::new(policy),
            audit_lock: Mutex::new(()),
            spawn_lock: Mutex::new(()),
            persist_lock: Mutex::new(()),
            flush_lock: Mutex::new(()),
            send_lock: Mutex::new(()),
            held: Mutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            dir: dir.to_path_buf(),
            nonce: format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ),
        });
        hub.persist();
        let (addr, join) = http::serve(Arc::clone(&hub))?;
        // The handle first: if writing hub.json fails, dropping it stops the
        // accept thread that is already serving.
        let handle = HubHandle {
            hub,
            addr,
            join: Some(join),
        };
        let body = serde_json::to_vec_pretty(&json!({
            "url": format!("http://{addr}"),
            "pid": std::process::id(),
            "nonce": handle.hub.nonce,
        }))
        .map_err(io::Error::other)?;
        tokens::write_private(&dir.join(HUB_FILE), &body)?;
        Ok(handle)
    }

    /// Mint (and persist) a token for an agent being launched.
    pub fn mint_file(&self, id: Identity) -> io::Result<PathBuf> {
        lock(&self.tokens).mint_file(id)
    }

    pub fn mint(&self, id: Identity) -> io::Result<String> {
        lock(&self.tokens).mint(id)
    }

    /// The tab closed: its token stops working.
    pub fn revoke_tab(&self, tab_id: &str) {
        lock(&self.tokens).revoke_tab(tab_id);
        lock(&self.held).remove(tab_id);
    }

    /// The helper in `helper_tab` exited before its first prompt was typed
    /// in: its request ends, saying so ([`HELPER_EXITED`]), and the caller
    /// is told. False when no open helper request has that tab (not yet
    /// opened, or already settled).
    pub fn helper_exited(&self, helper_tab: &str) -> bool {
        let now = self.config.clock.now_ms();
        let req = {
            let mut reqs = lock(&self.requests);
            let id = reqs
                .values()
                .find(|r| {
                    r.kind == RequestKind::Spawn
                        && r.state == RequestState::Pending
                        && r.tab_id.as_deref() == Some(helper_tab)
                })
                .map(|r| r.id.clone());
            let Some(r) = id.and_then(|id| reqs.get_mut(&id)) else {
                return false;
            };
            r.reason = Some(HELPER_EXITED.to_string());
            r.finish(RequestState::Denied, now);
            r.clone()
        };
        self.touched();
        self.announce_denied(&req);
        true
    }

    /// The task was archived or deleted: its tokens stop working, its
    /// "always allow" choice is forgotten, and its open requests end now
    /// (cards denied, asks and helpers expired). Askers in other tasks are
    /// told; nobody types into the archived task's tabs.
    pub fn revoke_task(&self, task_id: &str) {
        lock(&self.held).retain(|_, q| {
            q.retain(|h| h.to.task_id != task_id);
            !q.is_empty()
        });
        lock(&self.tokens).revoke_task(task_id);
        lock(&self.policy).forget_task(task_id);
        let now = self.config.clock.now_ms();
        let ended: Vec<Request> = {
            let mut reqs = lock(&self.requests);
            let ids: Vec<String> = reqs
                .values()
                .filter(|r| r.state.is_open() || r.is_opening())
                .filter(|r| r.task_id == task_id || r.from.task_id == task_id)
                .map(|r| r.id.clone())
                .collect();
            ids.iter()
                .filter_map(|id| {
                    let r = reqs.get_mut(id)?;
                    if r.state == RequestState::AwaitingApproval || r.is_opening() {
                        let name = if r.task_id == task_id {
                            &r.task_name
                        } else {
                            &r.from_task_name
                        };
                        r.reason = Some(format!("{name} was archived"));
                        r.finish(RequestState::Denied, now);
                    } else {
                        r.finish(RequestState::Expired, now);
                    }
                    Some(r.clone())
                })
                .collect()
        };
        if ended.is_empty() {
            // The forgotten always-allow must not come back on restart.
            self.persist();
            return;
        }
        self.touched();
        let tasks = self.host.tasks();
        for r in ended {
            if r.from.task_id == task_id {
                continue;
            }
            let line = match &r.reason {
                Some(why) => denied_line(&r.id, why),
                None => expired_line(&r.id, &r.to_name),
            };
            self.send(&target_of(&r.from), &line, None);
            self.audit_with(
                &tasks,
                &r.from.task_id,
                "oo.expired",
                json!({ "id": r.id, "outcome": r.state.as_str(), "reason": "task archived" }),
            );
        }
    }

    /// Keep only the tokens of these live tabs (call after a restart, once
    /// the app knows which agent tabs survived).
    pub fn retain_tabs(&self, live: &[String]) {
        lock(&self.tokens).retain_tabs(live);
    }

    /// A queued ask was typed into `tab_id` (the app flushed its queue):
    /// it becomes pending on that tab, and only that tab may reply. False
    /// when the request isn't a queued ask.
    pub fn delivered(&self, id: &str, tab_id: &str) -> bool {
        {
            let mut reqs = lock(&self.requests);
            let Some(r) = reqs.get_mut(id) else {
                return false;
            };
            if r.kind != RequestKind::Ask || r.state != RequestState::Queued {
                return false;
            }
            r.state = RequestState::Pending;
            r.tab_id = Some(tab_id.to_string());
            r.idle_since_ms = None;
        }
        self.touched();
        true
    }

    /// An agent opened (or is running) as `tab_id` in a task folder: type
    /// the asks queued for that folder into it, oldest first, framed as a
    /// live ask, and mark each [`delivered`](Self::delivered) to that tab.
    /// Stops at the first one the host could not type (the rest stay
    /// queued for a later try). Returns how many were delivered.
    ///
    /// Calls [`HubHost::deliver`]: run it where blocking on the host is fine.
    /// Concurrent flushes are serialised, so a line is never typed twice.
    pub fn flush_queued(&self, task_id: &str, worktree_id: &str, tab_id: &str) -> usize {
        let _one = lock(&self.flush_lock);
        let mut queued: Vec<Request> = lock(&self.requests)
            .values()
            .filter(|r| r.kind == RequestKind::Ask && r.state == RequestState::Queued)
            .filter(|r| r.task_id == task_id && r.worktree_id == worktree_id)
            // Never into its own asker (an agent in that folder asked it).
            .filter(|r| r.from.tab_id != tab_id)
            .cloned()
            .collect();
        if queued.is_empty() {
            return 0;
        }
        queued.sort_by_key(|r| (r.created_ms, r.id.clone()));
        let target = Target {
            task_id: task_id.to_string(),
            worktree_id: worktree_id.to_string(),
            tab_id: Some(tab_id.to_string()),
        };
        let mut sent = 0;
        for r in queued {
            // Answered or expired since the list was taken.
            let still = self
                .request(&r.id)
                .is_some_and(|x| x.state == RequestState::Queued);
            if !still {
                continue;
            }
            let line = ask_line(&r.from_name, &r.task_name, &r.text, &r.id);
            // Not held here: a held queued ask would be typed again by the
            // next flush. It stays queued for the folder instead.
            match self.send_now(&target, &line) {
                Delivery::Delivered => {
                    if self.delivered(&r.id, tab_id) {
                        sent += 1;
                        self.audit_request(&r, "oo.ask", "delivered", None);
                    }
                }
                Delivery::Queued | Delivery::Unavailable(_) | Delivery::Held => break,
            }
        }
        sent
    }

    /// Some live token belongs to this tab (it was launched as a task agent
    /// and hasn't closed).
    pub fn has_tab(&self, tab_id: &str) -> bool {
        lock(&self.tokens).has_tab(tab_id)
    }

    /// Spawn cards still waiting for the user (to show again after a
    /// restart), oldest first.
    pub fn pending_spawns(&self) -> Vec<SpawnRequest> {
        let reqs = lock(&self.requests);
        let mut cards: Vec<&Request> = reqs
            .values()
            .filter(|r| r.state == RequestState::AwaitingApproval)
            .collect();
        cards.sort_by_key(|r| (r.created_ms, r.id.clone()));
        cards.into_iter().map(spawn_request).collect()
    }

    /// The identity behind a token, if it is live.
    pub fn resolve(&self, token: &str) -> Option<Identity> {
        lock(&self.tokens).resolve(token).cloned()
    }

    /// Whether the user chose "Always allow this kind for this task" for any
    /// kind in this task (as it is now: a recreated task starts clean).
    pub fn always_allowed(&self, task_id: &str) -> bool {
        self.host
            .tasks()
            .iter()
            .find(|t| t.task_id == task_id)
            .is_some_and(|t| lock(&self.policy).has_grants(t))
    }

    /// "Stop always allowing": every kind in `task_id` asks again.
    pub fn stop_always_allowing(&self, task_id: &str) {
        lock(&self.policy).forget_task(task_id);
        self.persist();
    }

    /// Every request sent into `task_id` that the hub still keeps (open
    /// ones, and finished ones until they are pruned), oldest first: what
    /// the app's connector lines between a task's agents draw.
    pub fn requests_in(&self, task_id: &str) -> Vec<Request> {
        let reqs = lock(&self.requests);
        let mut out: Vec<Request> = reqs
            .values()
            .filter(|r| r.task_id == task_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        out
    }

    /// A request's current state (for the app's card and activity view).
    pub fn request(&self, id: &str) -> Option<Request> {
        lock(&self.requests).get(id).cloned()
    }

    /// The user's answer on a spawn card. Errors when the request is unknown
    /// or no longer waiting for approval (answered, expired).
    pub fn answer_spawn(&self, id: &str, answer: SpawnAnswer) -> Result<(), String> {
        let req = {
            let mut reqs = lock(&self.requests);
            let Some(r) = reqs.get_mut(id) else {
                return Err(format!("no spawn request {id}"));
            };
            if r.kind != RequestKind::Spawn || r.state != RequestState::AwaitingApproval {
                return Err(format!(
                    "spawn request {id} is {}, not awaiting approval",
                    r.state.as_str()
                ));
            }
            // Settled under the lock: a second answer, or expiry, can't race.
            if answer == SpawnAnswer::Deny {
                r.reason = Some("the user said no".into());
                r.finish(RequestState::Denied, self.config.clock.now_ms());
            } else {
                // Claimed: opening now. Nothing else may settle it.
                r.state = RequestState::Pending;
            }
            r.clone()
        };
        self.touched();
        let outcome = match answer {
            SpawnAnswer::Deny => "denied",
            SpawnAnswer::AllowOnce => "allowed",
            SpawnAnswer::AlwaysForTask => {
                if policy::sets_always(answer, &req.from.task_id, &req.task_id)
                    && !req.task_created_at.is_empty()
                {
                    lock(&self.policy).remember(policy::SpawnGrant {
                        task_id: req.task_id.clone(),
                        created_at: req.task_created_at.clone(),
                        kind: req.agent_kind.clone().unwrap_or_default(),
                    });
                    self.persist();
                    "always_allowed"
                } else {
                    "allowed"
                }
            }
        };
        self.audit_request(&req, "oo.approval", outcome, None);
        if answer == SpawnAnswer::Deny {
            self.announce_denied(&req);
        } else {
            self.open_spawn(id);
        }
        Ok(())
    }

    /// Expire overdue requests and tell askers whose target went idle
    /// without replying. The app calls this every few seconds.
    pub fn tick(&self) {
        let now = self.config.clock.now_ms();
        let tabs = lock(&self.requests).watched_tabs();
        let idle: HashMap<String, bool> = tabs
            .into_iter()
            .map(|t| {
                let idle = self.host.agent_idle(&t);
                (t, idle)
            })
            .collect();
        let notices = {
            let mut reqs = lock(&self.requests);
            let n = reqs.sweep(now, self.config.idle_grace.as_millis() as u64, &idle);
            let pruned = reqs.prune(now, KEEP_FINISHED.as_millis() as u64);
            (n, pruned)
        };
        let (notices, pruned) = notices;
        // After the sweep, so an ask that just expired is not typed.
        self.type_held();
        if notices.is_empty() {
            if pruned {
                self.persist();
            }
            return;
        }
        self.touched();
        let tasks = self.host.tasks();
        for n in notices {
            self.send(&target_of(&n.asker), &n.line, None);
            for task_id in &n.task_ids {
                self.audit_with(
                    &tasks,
                    task_id,
                    n.kind,
                    json!({ "id": n.request_id, "outcome": n.kind.trim_start_matches("oo.") }),
                );
            }
        }
    }

    // -------------------------------------------------------------- API ops

    fn op_agents(&self, who: &Identity) -> Result<Value, ApiError> {
        let agents = self.host.agents(&who.task_id);
        let tasks = self.host.tasks();
        let from = name_of(&agents, &tasks, who);
        let list: Vec<Value> = agents
            .iter()
            .map(|a| {
                json!({
                    "name": a.name,
                    "kind": a.kind,
                    "repo": a.repo,
                    "busy": a.busy,
                    "helper_of": a.helper_of,
                    "you": a.tab_id == who.tab_id,
                })
            })
            .collect();
        self.audit_with(
            &tasks,
            &who.task_id,
            "oo.agents",
            json!({ "from": from, "count": list.len() }),
        );
        Ok(json!({ "agents": list }))
    }

    fn op_tasks(&self, who: &Identity) -> Result<Value, ApiError> {
        let tasks = self.host.tasks();
        let list: Vec<Value> = tasks
            .iter()
            .map(|t| json!({ "name": t.name, "slug": t.slug, "repos": t.repos }))
            .collect();
        let from = name_of(&self.host.agents(&who.task_id), &tasks, who);
        self.audit_with(
            &tasks,
            &who.task_id,
            "oo.tasks",
            json!({ "from": from, "count": list.len() }),
        );
        Ok(json!({ "tasks": list }))
    }

    fn op_ask(
        &self,
        who: &Identity,
        to: &str,
        text: &str,
        timeout_min: Option<u64>,
        gone: &dyn Fn() -> bool,
    ) -> Result<RequestView, ApiError> {
        let to = one_line(to);
        let text = check_text(text)?;
        if to.is_empty() {
            return Err(ApiError::bad_request("say which agent to ask"));
        }
        let tasks = self.host.tasks();
        let task = find_task(&tasks, &who.task_id)
            .ok_or_else(|| ApiError::not_found("your task is no longer active"))?;
        let agents = self.host.agents(&who.task_id);
        let from_name = name_of(&agents, &tasks, who);
        let audit_refusal = |outcome: &str| {
            self.audit_with(
                &tasks,
                &who.task_id,
                "oo.ask",
                json!({ "from": from_name, "to": to, "text": preview(&text), "outcome": outcome }),
            );
        };
        let named: Vec<&AgentInfo> = agents
            .iter()
            .filter(|a| a.name.eq_ignore_ascii_case(&to))
            .collect();
        let (worktree_id, repo, tab_id, to_name) = match named.as_slice() {
            [a] => {
                if a.tab_id == who.tab_id {
                    return Err(ApiError::bad_request("you can't ask yourself"));
                }
                (
                    a.worktree_id.clone(),
                    a.repo.clone(),
                    Some(a.tab_id.clone()),
                    a.name.clone(),
                )
            }
            [] => match task
                .members
                .iter()
                .find(|m| m.repo.eq_ignore_ascii_case(&to))
            {
                Some(m) => (m.worktree_id.clone(), m.repo.clone(), None, m.repo.clone()),
                None => {
                    audit_refusal("not_found");
                    return Err(ApiError::not_found(format!(
                        "no agent called {to} in {}; see oo agents",
                        task.name
                    )));
                }
            },
            _ => {
                return Err(ApiError::conflict(format!(
                    "more than one agent is called {to} in {}",
                    task.name
                )))
            }
        };
        let now = self.config.clock.now_ms();
        let req = {
            let mut reqs = lock(&self.requests);
            // Counted and inserted under one lock, so parallel asks can't
            // all slip under the cap.
            if reqs.open_asks_from(&who.tab_id) >= MAX_OPEN_ASKS {
                drop(reqs);
                audit_refusal("refused");
                return Err(ApiError::refused(format!(
                    "you already have {MAX_OPEN_ASKS} open asks; wait for replies (oo wait) or let them expire"
                )));
            }
            let req = Request {
                id: reqs.new_id(),
                kind: RequestKind::Ask,
                from: who.clone(),
                from_name: from_name.clone(),
                from_task_name: task.name.clone(),
                task_id: who.task_id.clone(),
                task_name: task.name.clone(),
                task_created_at: task.created_at.clone(),
                worktree_id: worktree_id.clone(),
                repo,
                tab_id: tab_id.clone(),
                to_name,
                text: text.clone(),
                agent_kind: None,
                created_ms: now,
                expires_ms: now + self.timeout_ms(timeout_min),
                state: RequestState::Pending,
                reply: None,
                reason: None,
                idle_since_ms: None,
                finished_ms: None,
            };
            // Inserted before delivery: the target may reply at once.
            reqs.insert(req.clone());
            req
        };
        let target = Target {
            task_id: who.task_id.clone(),
            worktree_id,
            tab_id,
        };
        let line = ask_line(&from_name, &task.name, &text, &req.id);
        match self.send(&target, &line, Some(&req.id)) {
            // Held: it waits on that agent's prompt, then is typed.
            Delivery::Delivered | Delivery::Held => {}
            Delivery::Queued => {
                self.queue_for_folder(&req.id);
            }
            Delivery::Unavailable(why) => {
                lock(&self.requests).remove(&req.id);
                self.touched();
                self.audit_request(&req, "oo.ask", "unavailable", Some(&why));
                return Err(ApiError::unavailable(why));
            }
        }
        self.touched();
        let state = self.request(&req.id).map(|r| r.state).unwrap_or(req.state);
        self.audit_request(&req, "oo.ask", state.as_str(), None);
        Ok(self.wait_for(&req.id, true, gone))
    }

    fn op_reply(&self, who: &Identity, id: &str, text: &str) -> Result<RequestView, ApiError> {
        let text = check_text(text)?;
        let now = self.config.clock.now_ms();
        let req = {
            let mut reqs = lock(&self.requests);
            let Some(r) = reqs.get_mut(id).filter(|r| r.may_reply(who)) else {
                return Err(ApiError::not_found(format!("no request {id} for you")));
            };
            if !r.state.takes_reply() {
                return Err(ApiError::conflict(format!(
                    "request {id} is already {}",
                    r.state.as_str().replace('_', " ")
                )));
            }
            r.reply = Some(text.clone());
            r.finish(RequestState::Answered, now);
            r.clone()
        };
        self.touched();
        let tasks = self.host.tasks();
        let agents = self.host.agents(&who.task_id);
        let sender = agents
            .iter()
            .find(|a| a.tab_id == who.tab_id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| req.to_name.clone());
        self.send(
            &target_of(&req.from),
            &reply_line(&sender, &req.id, &text),
            None,
        );
        let detail = json!({
            "id": req.id, "from": sender, "to": req.from_name,
            "text": preview(&text), "outcome": "answered",
        });
        for task_id in both(&who.task_id, &req.from.task_id) {
            self.audit_with(&tasks, task_id, "oo.reply", detail.clone());
        }
        Ok(RequestView::of(&req))
    }

    fn op_wait(
        &self,
        who: &Identity,
        id: &str,
        gone: &dyn Fn() -> bool,
    ) -> Result<RequestView, ApiError> {
        let known = lock(&self.requests)
            .get(id)
            .is_some_and(|r| r.may_wait(who));
        if !known {
            return Err(ApiError::not_found(format!("no request {id} of yours")));
        }
        Ok(self.wait_for(id, false, gone))
    }

    fn op_spawn(
        &self,
        who: &Identity,
        args: &SpawnArgs,
        gone: &dyn Fn() -> bool,
    ) -> Result<RequestView, ApiError> {
        let kind = args.kind.trim().to_string();
        if kind.is_empty()
            || kind.chars().count() > MAX_KIND
            || !kind
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(ApiError::bad_request(format!(
                "{:?} is not an agent kind",
                one_line(&kind)
            )));
        }
        let chosen = match args
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            None => None,
            Some(l) => Some(check_label(l)?),
        };
        let text = check_text(&args.text)?;
        let tasks = self.host.tasks();
        let caller_agents = self.host.agents(&who.task_id);
        let from_name = name_of(&caller_agents, &tasks, who);
        let refuse = |task_ids: &[&str], why: &str| {
            for t in task_ids {
                self.audit_with(
                    &tasks,
                    t,
                    "oo.spawn",
                    json!({ "from": from_name, "kind": kind, "text": preview(&text),
                            "outcome": "refused", "reason": why }),
                );
            }
        };
        if who.is_helper() {
            refuse(&[&who.task_id], "helpers can't spawn");
            return Err(ApiError::refused("helpers can't spawn"));
        }
        let caller_task = find_task(&tasks, &who.task_id)
            .ok_or_else(|| ApiError::not_found("your task is no longer active"))?;
        let target = match args.task.as_deref().map(one_line).filter(|t| !t.is_empty()) {
            None => caller_task,
            Some(t) => tasks
                .iter()
                .find(|x| x.slug.eq_ignore_ascii_case(&t) || x.name.eq_ignore_ascii_case(&t))
                .ok_or_else(|| {
                    ApiError::not_found(format!("no active task called {t}; see oo tasks"))
                })?,
        };
        let own_task = target.task_id == who.task_id;
        let member = match args.repo.as_deref().map(one_line).filter(|r| !r.is_empty()) {
            Some(r) => target
                .members
                .iter()
                .find(|m| m.repo.eq_ignore_ascii_case(&r))
                .ok_or_else(|| {
                    ApiError::not_found(format!("{} has no repo called {r}", target.name))
                })?,
            None => {
                let own = own_task
                    .then(|| {
                        target
                            .members
                            .iter()
                            .find(|m| m.worktree_id == who.worktree_id)
                    })
                    .flatten();
                own.or(target.members.first())
                    .ok_or_else(|| ApiError::not_found(format!("{} has no folders", target.name)))?
            }
        };
        let target_agents = if own_task {
            caller_agents.clone()
        } else {
            self.host.agents(&target.task_id)
        };
        let host_taken = |label: &str| {
            target_agents
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case(label))
                || target.members.iter().any(|m| {
                    m.repo.eq_ignore_ascii_case(label)
                        || label.rsplit_once('-').is_some_and(|(repo, n)| {
                            repo.eq_ignore_ascii_case(&m.repo)
                                && !n.is_empty()
                                && n.bytes().all(|b| b.is_ascii_digit())
                        })
                })
        };
        let task_ids = both(&who.task_id, &target.task_id);
        let decision = policy::decide_spawn(
            who,
            &target.task_id,
            &target.name,
            self.host.live_helpers(&target.task_id),
            self.config.max_helpers,
            lock(&self.policy).allows(&policy::SpawnGrant {
                task_id: target.task_id.clone(),
                created_at: target.created_at.clone(),
                kind: kind.clone(),
            }),
        );
        if let SpawnDecision::Refuse(why) = &decision {
            refuse(&task_ids, why);
            return Err(ApiError::refused(why.clone()));
        }
        let now = self.config.clock.now_ms();
        let inserted = {
            let mut reqs = lock(&self.requests);
            let taken = |l: &str| host_taken(l) || reqs.label_in_use(&target.task_id, l);
            // Label choice and insertion under one lock: two spawns can't
            // both take the same free name.
            let label = match chosen {
                Some(l) if !taken(&l) => Ok(l),
                // In the caller's own task it may say so; in another task
                // it must not reveal which names exist there.
                Some(l) if own_task => Err(ApiError::bad_request(format!(
                    "the name {l} is taken in {}; pick another --label",
                    target.name
                ))),
                Some(l) => Ok((2..)
                    .map(|n| format!("{l} {n}"))
                    .find(|x| !taken(x))
                    .unwrap_or_default()),
                None => Ok((1..)
                    .map(|n| match n {
                        1 => format!("{kind} helper"),
                        n => format!("{kind} helper {n}"),
                    })
                    .find(|x| !taken(x))
                    .unwrap_or_default()),
            };
            let asks_user = !matches!(decision, SpawnDecision::Allow);
            match label {
                Err(e) => Err((e, "label taken")),
                Ok(_) if asks_user && reqs.cards_from(&who.tab_id) >= MAX_CARDS => Err((
                    ApiError::refused(format!(
                        "you already have {MAX_CARDS} helper requests waiting for the user"
                    )),
                    "too many waiting cards",
                )),
                Ok(label) => {
                    let req = Request {
                        id: reqs.new_id(),
                        kind: RequestKind::Spawn,
                        from: who.clone(),
                        from_name: from_name.clone(),
                        from_task_name: caller_task.name.clone(),
                        task_id: target.task_id.clone(),
                        task_name: target.name.clone(),
                        task_created_at: target.created_at.clone(),
                        worktree_id: member.worktree_id.clone(),
                        repo: member.repo.clone(),
                        tab_id: None,
                        to_name: label,
                        text: text.clone(),
                        agent_kind: Some(kind.clone()),
                        created_ms: now,
                        expires_ms: now + self.timeout_ms(args.timeout_min),
                        state: if asks_user {
                            RequestState::AwaitingApproval
                        } else {
                            RequestState::Pending
                        },
                        reply: None,
                        reason: None,
                        idle_since_ms: None,
                        finished_ms: None,
                    };
                    reqs.insert(req.clone());
                    Ok(req)
                }
            }
        };
        let req = match inserted {
            Ok(r) => r,
            Err((e, why)) => {
                refuse(&task_ids, why);
                return Err(e);
            }
        };
        self.touched();
        match decision {
            SpawnDecision::Allow => {
                self.audit_request(&req, "oo.spawn", "always_allowed", None);
                self.open_spawn(&req.id);
            }
            _ => {
                self.audit_request(&req, "oo.spawn", "awaiting_approval", None);
                self.host.request_spawn(&spawn_request(&req));
            }
        }
        Ok(self.wait_for(&req.id, true, gone))
    }

    // -------------------------------------------------------------- internals

    /// Type `line` into `to`, or hold it while that agent shows a prompt
    /// (and behind any line already held for it, so lines keep their
    /// order). `ask`: the ask the line carries, if any.
    fn send(&self, to: &Target, line: &str, ask: Option<&str>) -> Delivery {
        let _one = lock(&self.send_lock);
        let Some(tab) = to.tab_id.as_deref() else {
            return self.host.deliver(to, line);
        };
        let behind = lock(&self.held).get(tab).is_some_and(|q| !q.is_empty());
        if !behind {
            match self.host.deliver(to, line) {
                Delivery::Held => {}
                other => return other,
            }
        }
        self.hold(
            tab,
            HeldLine {
                to: to.clone(),
                line: line.to_string(),
                ask: ask.map(str::to_string),
            },
        );
        Delivery::Held
    }

    /// Type `line` into `to` now, or not at all: `Held` (nothing kept)
    /// while that agent shows a prompt or has lines held before it.
    fn send_now(&self, to: &Target, line: &str) -> Delivery {
        let _one = lock(&self.send_lock);
        let behind = to
            .tab_id
            .as_deref()
            .is_some_and(|tab| lock(&self.held).get(tab).is_some_and(|q| !q.is_empty()));
        if behind {
            return Delivery::Held;
        }
        self.host.deliver(to, line)
    }

    /// A pending ask the host queued for its folder (no agent runs there):
    /// whichever agent opens in the folder gets it, so the folder, not the
    /// old tab, may reply (until [`delivered`](Self::delivered) names the
    /// tab). True when it moved; the caller calls `touched`.
    fn queue_for_folder(&self, id: &str) -> bool {
        let mut reqs = lock(&self.requests);
        match reqs.get_mut(id) {
            Some(r) if r.kind == RequestKind::Ask && r.state == RequestState::Pending => {
                r.state = RequestState::Queued;
                r.tab_id = None;
                r.idle_since_ms = None;
                true
            }
            _ => false,
        }
    }

    /// Keep `held` for `tab`, dropping the oldest past [`MAX_HELD_LINES`].
    fn hold(&self, tab: &str, held: HeldLine) {
        let mut all = lock(&self.held);
        let queue = all.entry(tab.to_string()).or_default();
        queue.push_back(held);
        while queue.len() > MAX_HELD_LINES {
            queue.pop_front();
            eprintln!("[oo-hub] too many lines held for an agent at a prompt; dropped the oldest");
        }
    }

    /// Type one held line per agent whose prompt is gone, the oldest. One
    /// per tick: the host's view of the prompt is refreshed between ticks,
    /// and a typed line may bring up a new prompt. A tab still at its
    /// prompt keeps its lines; one that can no longer take them (closed,
    /// its agent gone) loses the line tried, except an ask the host queues
    /// for the folder, which waits there for the next agent.
    fn type_held(&self) {
        let _one = lock(&self.send_lock);
        let tabs: Vec<String> = lock(&self.held).keys().cloned().collect();
        for tab in tabs {
            // Asks that are no longer open are skipped, not typed.
            let next = loop {
                let front = lock(&self.held).get(&tab).and_then(|q| q.front().cloned());
                let Some(front) = front else { break None };
                let open = front
                    .ask
                    .as_deref()
                    .is_none_or(|id| self.request(id).is_some_and(|r| r.state.takes_reply()));
                if open {
                    break Some(front);
                }
                if let Some(q) = lock(&self.held).get_mut(&tab) {
                    q.pop_front();
                }
            };
            let Some(next) = next else { continue };
            let done = match self.host.deliver(&next.to, &next.line) {
                Delivery::Held => false,
                Delivery::Delivered => true,
                // An ask whose agent exited while it waited: it waits for
                // the folder now, as a fresh ask there would.
                Delivery::Queued if next.ask.is_some() => {
                    if next
                        .ask
                        .as_deref()
                        .is_some_and(|id| self.queue_for_folder(id))
                    {
                        self.touched();
                    }
                    true
                }
                Delivery::Queued | Delivery::Unavailable(_) => {
                    eprintln!("[oo-hub] a held line could not be typed; dropped it");
                    true
                }
            };
            if done {
                if let Some(q) = lock(&self.held).get_mut(&tab) {
                    q.pop_front();
                }
            }
        }
        lock(&self.held).retain(|_, q| !q.is_empty());
    }

    /// Open an allowed helper (claimed: `Pending` with no tab yet).
    fn open_spawn(&self, id: &str) {
        let Some(req) = self.request(id).filter(Request::is_opening) else {
            return;
        };
        // Things may have changed while the card waited.
        if find_task(&self.host.tasks(), &req.task_id).is_none() {
            self.deny_claimed(id, &format!("{} is no longer active", req.task_name));
            return;
        }
        if !lock(&self.tokens).has_tab(&req.from.tab_id) {
            self.deny_claimed(id, &format!("{} is no longer running", req.from_name));
            return;
        }
        // Held across the cap check and `open_helper` only.
        let opening = lock(&self.spawn_lock);
        if let Some(why) = policy::cap_reached(
            &req.task_name,
            self.host.live_helpers(&req.task_id),
            self.config.max_helpers,
        ) {
            drop(opening);
            self.deny_claimed(id, &why);
            return;
        }
        let helper_tab = format!("oo-helper-{}", uuid::Uuid::new_v4().simple());
        // A panicking host must not leave the spawn claimed forever (expiry
        // skips claimed spawns), so a panic counts as a failure to open.
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.host.open_helper(&spawn_request(&req), &helper_tab)
        }))
        .unwrap_or_else(|_| Err("the app failed while opening it".into()));
        drop(opening);
        match opened {
            Ok(()) => {
                let still_ours = {
                    let mut reqs = lock(&self.requests);
                    match reqs.get_mut(id).filter(|r| r.is_opening()) {
                        Some(r) => {
                            r.tab_id = Some(helper_tab.clone());
                            r.idle_since_ms = None;
                            true
                        }
                        None => false,
                    }
                };
                if !still_ours {
                    // Settled meanwhile (its task was archived): the tab is
                    // the app's to close.
                    return;
                }
                self.touched();
                let line = helper_joined_line(
                    &req.to_name,
                    req.agent_kind.as_deref().unwrap_or(""),
                    &req.task_name,
                    &req.repo,
                );
                self.send(&target_of(&req.from), &line, None);
                self.audit_request(&req, "oo.helper", "opened", None);
            }
            Err(e) => {
                // The app may have minted its token before failing.
                lock(&self.tokens).revoke_tab(&helper_tab);
                self.deny_claimed(id, &format!("the helper could not open: {e}"));
            }
        }
    }

    /// Deny a claimed spawn (being opened). A request settled meanwhile by
    /// something else is left alone.
    fn deny_claimed(&self, id: &str, reason: &str) {
        let now = self.config.clock.now_ms();
        let req = {
            let mut reqs = lock(&self.requests);
            let Some(r) = reqs.get_mut(id).filter(|r| r.is_opening()) else {
                return;
            };
            r.reason = Some(reason.to_string());
            r.finish(RequestState::Denied, now);
            r.clone()
        };
        self.touched();
        self.announce_denied(&req);
    }

    /// Tell the caller its spawn was denied, and audit it.
    fn announce_denied(&self, req: &Request) {
        let reason = req.reason.as_deref().unwrap_or("denied");
        self.send(&target_of(&req.from), &denied_line(&req.id, reason), None);
        self.audit_request(req, "oo.spawn", "denied", Some(reason));
    }

    /// Block until the request leaves a waiting state, the long-poll bound
    /// passes, the client hangs up, or the hub shuts down. The first call of
    /// an ask/spawn returns at once when queued (the asker is told); `oo
    /// wait` keeps waiting.
    fn wait_for(&self, id: &str, first_call: bool, gone: &dyn Fn() -> bool) -> RequestView {
        let deadline = Instant::now() + self.config.long_poll;
        let mut reqs = lock(&self.requests);
        let mut waited = false;
        loop {
            let Some(r) = reqs.get(id) else {
                return RequestView {
                    id: id.to_string(),
                    state: RequestState::Expired,
                    reply: None,
                    reason: None,
                    notice: None,
                };
            };
            let waiting = if first_call {
                matches!(
                    r.state,
                    RequestState::Pending | RequestState::AwaitingApproval
                )
            } else {
                r.state.keeps_waiting()
            };
            let now = Instant::now();
            if !waiting
                || now >= deadline
                || self.shutting_down.load(Ordering::SeqCst)
                || (waited && gone())
            {
                return RequestView::of(r);
            }
            waited = true;
            let slice = (deadline - now).min(GONE_POLL);
            reqs = self
                .changed
                .wait_timeout(reqs, slice)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// A request changed: wake long-polls and save.
    fn touched(&self) {
        self.changed.notify_all();
        self.persist();
    }

    /// Write open requests and always-allow to `<dir>/requests.json`
    /// (private, atomic). Snapshots are taken under `persist_lock`, so the
    /// newest one is always written last.
    fn persist(&self) {
        let _order = lock(&self.persist_lock);
        let state = {
            let reqs = lock(&self.requests);
            StateFile {
                requests: reqs.values().cloned().collect(),
                grants: lock(&self.policy).grants(),
            }
        };
        let res = serde_json::to_vec(&state)
            .map_err(io::Error::other)
            .and_then(|body| tokens::write_private(&self.dir.join(REQUESTS_FILE), &body));
        if let Err(e) = res {
            eprintln!("[oo-hub] saving {REQUESTS_FILE}: {e}");
        }
    }

    fn timeout_ms(&self, timeout_min: Option<u64>) -> u64 {
        timeout_min
            .unwrap_or(self.config.default_timeout_min)
            .clamp(1, MAX_TIMEOUT_MIN)
            * 60_000
    }

    fn stop(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _g = lock(&self.requests);
        self.changed.notify_all();
    }

    // -------------------------------------------------------------- audit

    /// One audit line per task the request touches (both, across tasks).
    fn audit_request(&self, r: &Request, kind: &str, outcome: &str, reason: Option<&str>) {
        let tasks = self.host.tasks();
        let mut detail = json!({
            "id": r.id,
            "from": r.from_name,
            "to": r.to_name,
            "text": preview(&r.text),
            "outcome": outcome,
        });
        if let Some(k) = &r.agent_kind {
            detail["kind"] = json!(k);
            detail["task"] = json!(r.task_name);
            detail["repo"] = json!(r.repo);
        }
        if let Some(why) = reason {
            detail["reason"] = json!(why);
        }
        for task_id in both(&r.from.task_id, &r.task_id) {
            self.audit_with(&tasks, task_id, kind, detail.clone());
        }
    }

    /// Append `{"ts","kind","oo_task_id","detail"}` to the task's audit
    /// file ([`audit_path`]; the broker's line shape). One `write_all` per line
    /// under a lock, so lines never interleave within this process.
    fn audit_with(&self, tasks: &[TaskInfo], task_id: &str, kind: &str, detail: Value) {
        let Some(task) = find_task(tasks, task_id) else {
            return;
        };
        let line = json!({
            "ts": rfc3339_utc(self.config.clock.now_ms() / 1000),
            "kind": kind,
            "oo_task_id": task_id,
            "detail": detail,
        });
        let mut buf = match serde_json::to_vec(&line) {
            Ok(b) => b,
            Err(_) => return,
        };
        buf.push(b'\n');
        let path = audit_path(&self.data_dir, &task.task_id, &task.slug);
        let _g = lock(&self.audit_lock);
        // The task's folder (or the worktree's state folder) is one agents
        // can write in: every folder from the data folder down is opened
        // without following a link, and the log is private.
        let res = os_compat::private_fs::append_private_under(&self.data_dir, &path, &buf);
        if let Err(e) = res {
            eprintln!("[oo-hub] audit {}: {e}", task.slug);
        }
    }
}

impl HubHandle {
    /// The shared hub, e.g. for a host that answers cards.
    pub fn hub(&self) -> Arc<Hub> {
        Arc::clone(&self.hub)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`, as written to `hub.json`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// A thread-safe token check for other servers (the per-task broker).
    pub fn resolver(&self) -> TokenResolver {
        let hub = Arc::clone(&self.hub);
        Arc::new(move |token: &str| hub.resolve(token))
    }

    /// Stop serving: long-polls return what they have, the accept thread
    /// exits.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let Some(join) = self.join.take() else { return };
        self.hub.stop();
        // Wake the accept loop.
        let _ = std::net::TcpStream::connect(self.addr);
        let _ = join.join();
        // Remove hub.json, unless a newer hub already wrote its own.
        let path = self.hub.dir.join(HUB_FILE);
        let ours = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|v| v["nonce"] == self.hub.nonce.as_str());
        if ours {
            let _ = std::fs::remove_file(&path);
        }
    }
}

impl Drop for HubHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::ops::Deref for HubHandle {
    type Target = Hub;
    fn deref(&self) -> &Hub {
        &self.hub
    }
}

// ------------------------------------------------------------------ helpers

fn find_task<'a>(tasks: &'a [TaskInfo], task_id: &str) -> Option<&'a TaskInfo> {
    tasks.iter().find(|t| t.task_id == task_id)
}

/// How others know `who`: its agent name, else its folder's repo.
fn name_of(agents: &[AgentInfo], tasks: &[TaskInfo], who: &Identity) -> String {
    if let Some(a) = agents.iter().find(|a| a.tab_id == who.tab_id) {
        return a.name.clone();
    }
    find_task(tasks, &who.task_id)
        .and_then(|t| t.members.iter().find(|m| m.worktree_id == who.worktree_id))
        .map(|m| m.repo.clone())
        .unwrap_or_else(|| "an agent".to_string())
}

fn target_of(who: &Identity) -> Target {
    Target {
        task_id: who.task_id.clone(),
        worktree_id: who.worktree_id.clone(),
        tab_id: Some(who.tab_id.clone()),
    }
}

fn spawn_request(r: &Request) -> SpawnRequest {
    SpawnRequest {
        id: r.id.clone(),
        from: r.from.clone(),
        from_name: r.from_name.clone(),
        from_task_name: r.from_task_name.clone(),
        kind: r.agent_kind.clone().unwrap_or_default(),
        task_id: r.task_id.clone(),
        task_name: r.task_name.clone(),
        worktree_id: r.worktree_id.clone(),
        repo: r.repo.clone(),
        label: r.to_name.clone(),
        message: r.text.clone(),
    }
}

/// `a`, plus `b` when it differs.
fn both<'a>(a: &'a str, b: &'a str) -> Vec<&'a str> {
    if a == b {
        vec![a]
    } else {
        vec![a, b]
    }
}

fn check_text(text: &str) -> Result<String, ApiError> {
    let text = one_line(text);
    if text.is_empty() {
        return Err(ApiError::bad_request("the message is empty"));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(ApiError::bad_request(format!(
            "the message is longer than {MAX_TEXT} characters"
        )));
    }
    Ok(text)
}

/// A helper label: `[A-Za-z0-9 ._-]{1,40}`, not a reserved name.
fn check_label(label: &str) -> Result<String, ApiError> {
    let ok = !label.is_empty()
        && label.chars().count() <= MAX_LABEL
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'));
    if !ok {
        return Err(ApiError::bad_request(format!(
            "a label is 1-{MAX_LABEL} letters, digits, spaces, '.', '_' or '-'"
        )));
    }
    // `coordinator-<n>` is how the app names the coordinator's extra
    // agents (the label is ASCII here, so byte slicing is safe).
    let coordinator_n = label.len() > 12
        && label[..12].eq_ignore_ascii_case("coordinator-")
        && label[12..].bytes().all(|b| b.is_ascii_digit());
    if coordinator_n
        || RESERVED_LABELS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(label))
    {
        return Err(ApiError::bad_request(format!("{label} is a reserved name")));
    }
    Ok(label.to_string())
}

/// Read `requests.json`. A spawn that was being opened when the app went
/// down is denied (its helper may or may not exist; the user can ask again).
fn load_state(dir: &Path, now_ms: u64) -> (Requests, Policy) {
    let path = dir.join(REQUESTS_FILE);
    let file = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<StateFile>(&text).unwrap_or_else(|e| {
            eprintln!(
                "[oo-hub] {}: {e}; starting with no requests",
                path.display()
            );
            StateFile::default()
        }),
        Err(_) => StateFile::default(),
    };
    let mut requests = Requests::default();
    for mut r in file.requests {
        if r.is_opening() {
            r.reason = Some("the app restarted while the helper was opening".into());
            r.finish(RequestState::Denied, now_ms);
        }
        requests.insert(r);
    }
    let mut policy = Policy::default();
    for grant in file.grants {
        policy.remember(grant);
    }
    (requests, policy)
}

fn preview(text: &str) -> String {
    text.chars().take(AUDIT_PREVIEW).collect()
}

/// `secs` since the epoch as `YYYY-MM-DDTHH:MM:SSZ` (same as the broker's).
fn rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's days-from-civil, inverted.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem / 60) % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_flattens_and_strips() {
        assert_eq!(one_line("a\r\n\r\nb\tc"), "a b c");
        assert_eq!(one_line("x\u{1b}[31my\u{202e}z"), "x[31myz");
        assert_eq!(one_line("  \n "), "");
    }

    #[test]
    fn rfc3339_known_instant() {
        assert_eq!(rfc3339_utc(1_800_000_000), "2027-01-15T08:00:00Z");
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
    }
}
