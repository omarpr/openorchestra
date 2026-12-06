//! Asks and spawns, and their lifecycle: who may answer or wait on one, and
//! the time-driven transitions (expiry, idle without a reply).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::tokens::Identity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Ask,
    Spawn,
}

/// Where a request stands. Wire names are snake_case (`awaiting_approval`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// Delivered (or the helper opened); waiting for `oo reply`.
    Pending,
    /// The repo had no agent running; delivered when one opens.
    Queued,
    /// A spawn card is waiting for the user.
    AwaitingApproval,
    Answered,
    /// The target went idle without replying; a reply is still accepted.
    IdleNoReply,
    Denied,
    Expired,
}

impl RequestState {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestState::Pending => "pending",
            RequestState::Queued => "queued",
            RequestState::AwaitingApproval => "awaiting_approval",
            RequestState::Answered => "answered",
            RequestState::IdleNoReply => "idle_no_reply",
            RequestState::Denied => "denied",
            RequestState::Expired => "expired",
        }
    }

    /// `oo reply` is accepted.
    pub fn takes_reply(self) -> bool {
        matches!(
            self,
            RequestState::Pending | RequestState::Queued | RequestState::IdleNoReply
        )
    }

    /// `oo wait` keeps waiting.
    pub fn keeps_waiting(self) -> bool {
        matches!(
            self,
            RequestState::Pending | RequestState::Queued | RequestState::AwaitingApproval
        )
    }

    /// Still able to expire.
    pub fn is_open(self) -> bool {
        self.takes_reply() || self == RequestState::AwaitingApproval
    }
}

/// One ask or spawn. Serde-derivable so it can be persisted later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub kind: RequestKind,
    pub from: Identity,
    pub from_name: String,
    pub from_task_name: String,
    /// Where it was sent: the target agent's task and member.
    pub task_id: String,
    pub task_name: String,
    #[serde(default)]
    pub task_created_at: String,
    pub worktree_id: String,
    pub repo: String,
    /// The target agent tab: the asked agent, or the helper once it opened.
    /// `None` while queued (no agent yet) or awaiting approval.
    pub tab_id: Option<String>,
    /// The target's name: agent name, repo, or helper label.
    pub to_name: String,
    pub text: String,
    /// Spawn only: the agent kind to open.
    pub agent_kind: Option<String>,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub state: RequestState,
    pub reply: Option<String>,
    /// Why it was denied, when it was.
    pub reason: Option<String>,
    /// First tick that saw the target idle, while pending.
    pub idle_since_ms: Option<u64>,
    /// When it reached a state that takes no more transitions.
    pub finished_ms: Option<u64>,
}

impl Request {
    /// The asked agent (or helper, or an agent that opened in a queued
    /// request's folder) may reply. A queued ask never learns which tab got
    /// it, so the folder is the address, minus the asker itself (it may sit
    /// in the folder it asked).
    pub fn may_reply(&self, who: &Identity) -> bool {
        if who.task_id != self.task_id {
            return false;
        }
        match (&self.tab_id, self.kind, self.state) {
            (Some(tab), _, _) => &who.tab_id == tab,
            (None, RequestKind::Ask, _) => {
                who.worktree_id == self.worktree_id && who.tab_id != self.from.tab_id
            }
            (None, RequestKind::Spawn, _) => false,
        }
    }

    /// Only the agent that asked may wait on it.
    pub fn may_wait(&self, who: &Identity) -> bool {
        who.tab_id == self.from.tab_id && who.task_id == self.from.task_id
    }

    /// An allowed spawn whose helper is being opened (claimed, no tab yet).
    pub fn is_opening(&self) -> bool {
        self.kind == RequestKind::Spawn
            && self.state == RequestState::Pending
            && self.tab_id.is_none()
    }

    pub fn finish(&mut self, state: RequestState, now_ms: u64) {
        self.state = state;
        self.idle_since_ms = None;
        if self.finished_ms.is_none() {
            self.finished_ms = Some(now_ms);
        }
    }
}

/// A line the hub types into an asker after a time-driven transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub request_id: String,
    pub asker: Identity,
    pub line: String,
    /// Audit kind: `oo.expired` or `oo.idle`.
    pub kind: &'static str,
    pub task_ids: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Requests {
    map: HashMap<String, Request>,
}

impl Requests {
    /// A short id, unique among live requests (agents type it back).
    pub fn new_id(&self) -> String {
        loop {
            let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
            if !self.map.contains_key(&id) {
                return id;
            }
        }
    }

    pub fn insert(&mut self, req: Request) {
        self.map.insert(req.id.clone(), req);
    }

    pub fn get(&self, id: &str) -> Option<&Request> {
        self.map.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Request> {
        self.map.get_mut(id)
    }

    pub fn remove(&mut self, id: &str) -> Option<Request> {
        self.map.remove(id)
    }

    pub fn values(&self) -> impl Iterator<Item = &Request> {
        self.map.values()
    }

    /// Pending requests whose target tab should be checked for idleness.
    pub fn watched_tabs(&self) -> Vec<String> {
        let mut tabs: Vec<String> = self
            .map
            .values()
            .filter(|r| r.state == RequestState::Pending)
            .filter_map(|r| r.tab_id.clone())
            .collect();
        tabs.sort();
        tabs.dedup();
        tabs
    }

    /// Expire overdue requests and flag targets idle past the grace period.
    /// `idle` answers for the tabs [`watched_tabs`](Self::watched_tabs) gave.
    pub fn sweep(
        &mut self,
        now_ms: u64,
        grace_ms: u64,
        idle: &HashMap<String, bool>,
    ) -> Vec<Notice> {
        let mut notices = Vec::new();
        for r in self.map.values_mut() {
            // A spawn the user allowed is being opened right now; the
            // opener settles it.
            if r.is_opening() {
                continue;
            }
            if r.state.is_open() && now_ms >= r.expires_ms {
                let line = match (r.kind, r.state) {
                    (RequestKind::Spawn, RequestState::AwaitingApproval) => {
                        crate::spawn_expired_line(&r.id)
                    }
                    _ => crate::expired_line(&r.id, &r.to_name),
                };
                r.finish(RequestState::Expired, now_ms);
                notices.push(notice(r, line, "oo.expired"));
                continue;
            }
            if r.state != RequestState::Pending {
                continue;
            }
            let Some(tab) = &r.tab_id else { continue };
            if idle.get(tab).copied().unwrap_or(false) {
                let since = *r.idle_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= grace_ms {
                    r.state = RequestState::IdleNoReply;
                    r.idle_since_ms = None;
                    let line = crate::idle_line(&r.to_name);
                    notices.push(notice(r, line, "oo.idle"));
                }
            } else {
                r.idle_since_ms = None;
            }
        }
        notices.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        notices
    }

    /// Drop requests finished more than `keep_ms` ago, so memory stays
    /// bounded; `oo wait` on one then says it is unknown.
    /// Returns whether anything was dropped.
    pub fn prune(&mut self, now_ms: u64, keep_ms: u64) -> bool {
        let before = self.map.len();
        self.map.retain(|_, r| match r.finished_ms {
            Some(t) => now_ms.saturating_sub(t) < keep_ms,
            None => true,
        });
        self.map.len() != before
    }

    /// Asks from this tab still waiting for a reply.
    pub fn open_asks_from(&self, tab_id: &str) -> usize {
        self.map
            .values()
            .filter(|r| r.kind == RequestKind::Ask && r.from.tab_id == tab_id)
            .filter(|r| r.state.takes_reply())
            .count()
    }

    /// Spawn cards from this tab waiting for the user.
    pub fn cards_from(&self, tab_id: &str) -> usize {
        self.map
            .values()
            .filter(|r| r.from.tab_id == tab_id && r.state == RequestState::AwaitingApproval)
            .count()
    }

    /// An open spawn into `task_id` already uses this label.
    pub fn label_in_use(&self, task_id: &str, label: &str) -> bool {
        self.map.values().any(|r| {
            r.kind == RequestKind::Spawn
                && r.task_id == task_id
                && r.state.is_open()
                && r.to_name.eq_ignore_ascii_case(label)
        })
    }
}

fn notice(r: &Request, line: String, kind: &'static str) -> Notice {
    let mut task_ids = vec![r.from.task_id.clone()];
    if r.task_id != r.from.task_id {
        task_ids.push(r.task_id.clone());
    }
    Notice {
        request_id: r.id.clone(),
        asker: r.from.clone(),
        line,
        kind,
        task_ids,
    }
}
