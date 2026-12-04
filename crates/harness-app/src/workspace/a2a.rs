//! A2A broker lifecycle for multi-member openOrchestra tasks.

use super::*;

use a2a_broker::{
    BrokerConfig, BrokerServer, BrokerState, FileBridge, InboxDelivery, InboxMessage,
    MemberEndpoint, TokenCheck,
};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

/// Where the `oo` hub's token check lands once the hub is up. Brokers can
/// start before it (the selected pane is restored first), so each one holds
/// the slot, not the check, and refuses every token until it is filled.
pub(crate) type OoTokenSlot = Arc<RwLock<Option<::oo_hub::TokenResolver>>>;

/// The helper files older builds wrote into a task's `a2a` folder. Their
/// curl lines carried the task's key; agents now use `oo`.
pub(crate) const RETIRED_HELPERS: [&str; 5] = [
    "delegate.sh",
    "complete.sh",
    "status.sh",
    "reject.sh",
    "mcp-tools.json",
];

/// A broker's token check for task `task_id`: a live `oo` token of an
/// agent in that task. A token from another task opens nothing here.
pub(crate) fn broker_token_check(slot: &OoTokenSlot, task_id: &str) -> TokenCheck {
    let slot = Arc::clone(slot);
    let task_id = task_id.to_string();
    Arc::new(move |token: &str| {
        let resolver = match slot.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        resolver
            .and_then(|resolve| resolve(token))
            .is_some_and(|who| who.task_id == task_id)
    })
}

/// Delete what older builds left in `a2a_dir`: the helper scripts (the
/// broker deletes its own key file). A link is removed, never followed.
fn retire_a2a_helpers(a2a_dir: &std::path::Path) {
    for name in RETIRED_HELPERS {
        let path = a2a_dir.join(name);
        if std::fs::symlink_metadata(&path).is_ok()
            && let Err(e) = std::fs::remove_file(&path)
        {
            log::warn!("could not delete {}: {e}", path.display());
        }
    }
}

/// Start `task`'s broker on an ephemeral loopback port, authenticating
/// with `check`, after clearing out the retired helpers.
pub(crate) fn start_task_broker(
    task: &worktrees::Task,
    tasks_root: &std::path::Path,
    check: TokenCheck,
    on_inbox: crossbeam_channel::Sender<InboxDelivery>,
) -> std::io::Result<a2a_broker::BrokerHandle> {
    let a2a_dir = tasks_root.join(&task.slug).join("a2a");
    std::fs::create_dir_all(&a2a_dir)?;
    retire_a2a_helpers(&a2a_dir);
    // The coordinator is its own endpoint, cwd the task folder; every
    // repo, the former home included, is a specialist.
    let members: Vec<MemberEndpoint> = std::iter::once(MemberEndpoint {
        worktree_id: a2a_broker::COORDINATOR_TENANT.into(),
        repo: "coordinator".into(),
        path: worktrees::task_coordinator_dir(tasks_root, &task.slug),
        is_coordinator: true,
    })
    .chain(task.members.iter().map(|m| MemberEndpoint {
        worktree_id: m.worktree_id.clone(),
        repo: m.repo.clone(),
        path: m.path.clone(),
        is_coordinator: false,
    }))
    .collect();
    let bridge = Arc::new(FileBridge::new(&a2a_dir)?);
    let bind: SocketAddr = ([127, 0, 0, 1], 0).into();
    let config = BrokerConfig {
        oo_task_id: task.id.clone(),
        task_slug: task.slug.clone(),
        task_name: task.name.clone(),
        coordinator_tenant: a2a_broker::COORDINATOR_TENANT.into(),
        members,
        a2a_dir,
        bind,
    };
    // The sidebar's connector lines come from the `oo` hub, not from the
    // broker's task store: no change hook.
    let state =
        BrokerState::with_hooks(config, bridge, None, Some(on_inbox))?.with_token_check(check);
    BrokerServer::start(state)
}

impl HarnessWorkspace {
    /// Start (or reuse) the localhost A2A broker for a multi-member task.
    pub(crate) fn ensure_task_broker(&mut self, task_id: &str) {
        if self.task_brokers.contains_key(task_id) {
            return;
        }
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        if task.members.len() < 2 {
            return;
        }
        let tasks_root = self.data_dir.join("tasks");
        let handle = match start_task_broker(
            &task,
            &tasks_root,
            broker_token_check(&self.oo_token_slot, task_id),
            self.a2a_inbox_tx.clone(),
        ) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("a2a broker start failed: {e}");
                return;
            }
        };
        self.task_brokers
            .insert(task_id.to_string(), TaskBrokerInfo { handle });
        log::info!("a2a broker started for task {task_id}");
    }

    pub(crate) fn shutdown_task_broker(&mut self, task_id: &str) {
        if let Some(info) = self.task_brokers.remove(task_id) {
            info.handle.shutdown();
            log::info!("a2a broker stopped for task {task_id}");
        }
    }

    /// Deliver an A2A inbox message into the specialist's agent tmux session,
    /// or queue it until an Agent tab is available.
    pub(crate) fn deliver_a2a_inbox(&mut self, delivery: InboxDelivery) {
        let pane_key = a2a_broker::task_member_pane_key(&delivery.oo_task_id, &delivery.tenant);
        if self.try_inject_a2a_message(&pane_key, &delivery.message) {
            return;
        }
        self.a2a_pending_inject
            .entry(pane_key)
            .or_default()
            .push(delivery.message);
        log::info!(
            "a2a inbox queued for {} (no live agent session yet)",
            delivery.tenant
        );
    }

    /// Flush any queued A2A inbox lines for a member pane (e.g. after Open Agent).
    pub(crate) fn flush_a2a_inbox_for_pane(&mut self, pane_key: &str) {
        let Some(pending) = self.a2a_pending_inject.remove(pane_key) else {
            return;
        };
        let mut still = Vec::new();
        for msg in pending {
            if !self.try_inject_a2a_message(pane_key, &msg) {
                still.push(msg);
            }
        }
        if !still.is_empty() {
            self.a2a_pending_inject.insert(pane_key.to_string(), still);
        }
    }

    fn try_inject_a2a_message(&self, pane_key: &str, msg: &InboxMessage) -> bool {
        if !self.has_tmux {
            return false;
        }
        let Some(session) = self.agent_tmux_session_for(pane_key) else {
            return false;
        };
        let line = format_a2a_inject(msg);
        crate::tmux::send_keys_async(&session, &line);
        log::info!("a2a inbox queued for injection into session {session}");
        true
    }

    /// Prefer a live Agent-tab tmux session for this pane key.
    fn agent_tmux_session_for(&self, pane_key: &str) -> Option<String> {
        let live = crate::tmux::live_sessions();
        let is_live = |name: &str| live.iter().any(|s| s == name);

        if let Some(pane) = self.panes.get(pane_key) {
            if let Some(tab) = pane.active_tab()
                && tab.agent.is_some()
            {
                let name = crate::tmux::session_name(pane_key, tab.id);
                if is_live(&name) {
                    return Some(name);
                }
            }
            for tab in pane.tabs.iter().rev() {
                if tab.agent.is_some() {
                    let name = crate::tmux::session_name(pane_key, tab.id);
                    if is_live(&name) {
                        return Some(name);
                    }
                }
            }
        }

        if let Some(wp) = self.panes_state.worktrees.get(pane_key) {
            for t in wp.tabs.iter().rev() {
                if matches!(t.kind, crate::panes_state::TabRecordKind::Agent(_)) {
                    let name = crate::tmux::session_name(pane_key, t.id);
                    if is_live(&name) {
                        return Some(name);
                    }
                }
            }
        }
        None
    }
}

/// The line typed into an agent for a message that came in over A2A, framed
/// as coming from a peer, not the user. No hint to answer: the broker's ids
/// are not `oo` request ids, and the scripts the hint used to name are
/// gone. Agents answer each other with `oo`.
fn format_a2a_inject(msg: &InboxMessage) -> String {
    // Flatten newlines so tmux send-keys -l + Enter does not submit mid-message.
    let text = msg
        .text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect::<String>();
    let from = match msg.from_tenant.as_deref() {
        Some(tenant) => format!("from {tenant}, another agent in this task"),
        None => "from an A2A client of this task".to_string(),
    };
    format!(
        "[openOrchestra A2A] task_id={} {from} (not the user): {text}",
        msg.a2a_task_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn msg(text: &str, reply: bool) -> InboxMessage {
        InboxMessage {
            a2a_task_id: "a2a-1".into(),
            context_id: "t1".into(),
            from_tenant: Some("wt-api".into()),
            text: text.into(),
            created_at: "2026-11-15T00:00:00Z".into(),
            reply,
        }
    }

    #[test]
    fn reply_inject_is_one_framed_line() {
        let line = format_a2a_inject(&msg("completed by api:\nshipped", true));
        assert_eq!(
            line,
            "[openOrchestra A2A] task_id=a2a-1 from wt-api, another agent in this task \
             (not the user): completed by api: shipped"
        );
    }

    #[test]
    fn delegation_inject_names_no_retired_script() {
        // The broker's ids aren't `oo` request ids, so no `oo reply` hint
        // (it would fail), and the scripts it used to name are gone.
        let line = format_a2a_inject(&msg("add the endpoint", false));
        assert_eq!(
            line,
            "[openOrchestra A2A] task_id=a2a-1 from wt-api, another agent in this task \
             (not the user): add the endpoint"
        );
        assert!(!line.contains("complete.sh"));
        let mut anon = msg("hi", false);
        anon.from_tenant = None;
        assert!(
            format_a2a_inject(&anon).contains("from an A2A client of this task (not the user)")
        );
    }

    fn two_repo_task() -> worktrees::Task {
        let member = |repo: &str| worktrees::TaskMember {
            repo: repo.into(),
            worktree_id: format!("{repo}/auth"),
            path: PathBuf::from(format!("/wt/{repo}/auth")),
            branch: "feat/auth".into(),
        };
        worktrees::Task {
            id: "task-a".into(),
            name: "add auth".into(),
            slug: "auth".into(),
            home_repo: "jam".into(),
            members: vec![member("jam"), member("api")],
            agent_kind: Default::default(),
            created_at: "t".into(),
            archived: false,
            archived_at: None,
        }
    }

    fn status_of(addr: SocketAddr, token: &str) -> String {
        use std::io::{BufRead, BufReader, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(
            s,
            "GET /.well-known/agent-card.json HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\r\n"
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        line
    }

    #[test]
    fn no_helper_scripts_are_written() {
        let tmp = tempfile::tempdir().unwrap();
        let tasks_root = tmp.path().join("tasks");
        let a2a_dir = tasks_root.join("auth").join("a2a");
        std::fs::create_dir_all(&a2a_dir).unwrap();
        // What an older build left behind, key included.
        for f in RETIRED_HELPERS {
            std::fs::write(a2a_dir.join(f), "curl -H 'Authorization: Bearer oo-old'").unwrap();
        }
        std::fs::write(a2a_dir.join("credentials.json"), r#"{"api_key":"oo-old"}"#).unwrap();
        let (inbox_tx, _inbox_rx) = crossbeam_channel::unbounded();
        let slot = OoTokenSlot::default();
        let handle = start_task_broker(
            &two_repo_task(),
            &tasks_root,
            broker_token_check(&slot, "task-a"),
            inbox_tx,
        )
        .unwrap();
        for f in RETIRED_HELPERS.iter().chain(["credentials.json"].iter()) {
            assert!(!a2a_dir.join(f).exists(), "{f} should be gone");
        }
        let left: Vec<_> = std::fs::read_dir(&a2a_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".sh") || n.ends_with(".json"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // The old key opens nothing.
        assert!(status_of(handle.addr, "oo-old").contains(" 401 "));
        handle.shutdown();
    }

    #[test]
    fn a_token_opens_only_its_own_tasks_broker() {
        let slot = OoTokenSlot::default();
        let check = broker_token_check(&slot, "task-a");
        // Before the hub is up: nobody.
        assert!(!check("tok-a"));
        let identity = |task: &str| ::oo_hub::Identity {
            task_id: task.into(),
            worktree_id: "jam/auth".into(),
            tab_id: "7".into(),
            role: ::oo_hub::Role::Agent,
        };
        let resolver: ::oo_hub::TokenResolver = Arc::new(move |t: &str| match t {
            "tok-a" => Some(identity("task-a")),
            "tok-b" => Some(identity("task-b")),
            _ => None,
        });
        *slot.write().unwrap() = Some(resolver);
        // The same check sees the hub once it is set.
        assert!(check("tok-a"));
        assert!(!check("tok-b"), "another task's token");
        assert!(!check("oo-old"));
        assert!(!check(""));
    }
}
