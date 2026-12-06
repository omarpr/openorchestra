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

/// How many times, a second apart, an inbox message waits for an agent to
/// be running in its tab before it goes back in the queue.
const A2A_INJECT_TRIES: u32 = 10;

/// One inbox message to type: `done` hears whether it was.
struct InjectJob {
    target: crate::conductor::AgentTarget,
    key: String,
    session: String,
    line: String,
    done: futures::channel::oneshot::Sender<bool>,
}

/// The one thread that types inbox messages, in the order they came:
/// typing is two tmux calls (text, then Enter), so two at once could
/// interleave into one garbled line. Its own thread, not the background
/// pool: an agent just launched (the flush after Open Agent) may take a few
/// seconds to show up, and that wait must not hold a pool thread. A message
/// is typed only once an agent, not a shell, runs in its tab, as the hub's
/// typer does: a shell would run a peer's text as a command.
fn inject_worker() -> Result<std::sync::mpsc::Sender<InjectJob>, String> {
    use std::sync::{Mutex, OnceLock, mpsc};
    static WORKER: OnceLock<Result<Mutex<mpsc::Sender<InjectJob>>, String>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<InjectJob>();
        std::thread::Builder::new()
            .name("a2a-inject".into())
            .spawn(move || {
                for job in rx {
                    let mut typed = false;
                    for attempt in 0..A2A_INJECT_TRIES {
                        if attempt > 0 {
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        if super::state::tmux_agent_alive(&job.target, &job.key) == Some(true) {
                            typed = crate::tmux::send_keys(&job.session, &job.line);
                            break;
                        }
                    }
                    let _ = job.done.send(typed);
                }
            })
            .map(|_| Mutex::new(tx))
            .map_err(|e| e.to_string())
    });
    match worker {
        Ok(tx) => Ok(match tx.lock() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }),
        Err(e) => Err(e.clone()),
    }
}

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
/// agent in that task, answered with that agent's tenant (its member's
/// worktree id, or the coordinator's). A token from another task opens
/// nothing here.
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
            .filter(|who| who.task_id == task_id)
            .map(|who| who.worktree_id)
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
    // Owner-only: inter-agent messages and the audit trail live here. It
    // sits in the task folder agents work in: a link there is refused.
    os_compat::private_fs::ensure_private_dir(&a2a_dir)?;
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
    pub(crate) fn deliver_a2a_inbox(&mut self, delivery: InboxDelivery, cx: &mut Context<Self>) {
        let pane_key = a2a_broker::task_member_pane_key(&delivery.oo_task_id, &delivery.tenant);
        if self.try_inject_a2a_message(&pane_key, &delivery.message, cx) {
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
    pub(crate) fn flush_a2a_inbox_for_pane(&mut self, pane_key: &str, cx: &mut Context<Self>) {
        let Some(pending) = self.a2a_pending_inject.remove(pane_key) else {
            return;
        };
        let mut still = Vec::new();
        for msg in pending {
            if !self.try_inject_a2a_message(pane_key, &msg, cx) {
                still.push(msg);
            }
        }
        if !still.is_empty() {
            self.a2a_pending_inject.insert(pane_key.to_string(), still);
        }
    }

    /// `false` when there is no agent session to type into (the caller
    /// queues `msg`). Otherwise it is taken: [`inject_worker`] types it
    /// only if an agent, not a shell, is running in that tab; if not, it
    /// goes back in the queue for the next agent to open there.
    fn try_inject_a2a_message(
        &self,
        pane_key: &str,
        msg: &InboxMessage,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.has_tmux {
            return false;
        }
        let Some((session, tab)) = self.agent_tmux_session_for(pane_key) else {
            return false;
        };
        let target = crate::conductor::AgentTarget::new(
            &self.a2a_agent_root(pane_key).unwrap_or_default(),
            Some(tab),
        );
        let (done, rx) = futures::channel::oneshot::channel::<bool>();
        let job = InjectJob {
            target,
            key: pane_key.to_string(),
            session,
            line: format_a2a_inject(msg),
            done,
        };
        if let Err(e) = inject_worker().and_then(|w| w.send(job).map_err(|e| e.to_string())) {
            log::warn!("a2a: could not hand an inbox message to its typing thread: {e}");
            return false;
        }
        let key = pane_key.to_string();
        let msg = msg.clone();
        cx.spawn(async move |view, cx| {
            if rx.await.unwrap_or(false) {
                log::info!("a2a inbox message typed into {key}");
                return;
            }
            let _ = view.update(cx, |ws, _| {
                // Not for a task archived (or a pane torn down) meanwhile.
                if ws.a2a_agent_root(&key).is_none() {
                    return;
                }
                log::info!("a2a inbox message for {key} kept: no agent running there to take it");
                ws.a2a_pending_inject.entry(key).or_default().push(msg);
            });
        })
        .detach();
        true
    }

    /// The agents' folder for a task pane key: the member's worktree, or
    /// the task's coordinator folder.
    fn a2a_agent_root(&self, pane_key: &str) -> Option<std::path::PathBuf> {
        let tasks_root = self.data_dir.join("tasks");
        self.task_store.active().find_map(|task| {
            task.members
                .iter()
                .find(|m| a2a_broker::task_member_pane_key(&task.id, &m.worktree_id) == pane_key)
                .map(|m| m.path.clone())
                .or_else(|| {
                    (a2a_broker::coordinator_pane_key(&task.id) == pane_key)
                        .then(|| worktrees::task_coordinator_dir(&tasks_root, &task.slug))
                })
        })
    }

    /// Prefer a live Agent-tab tmux session for this pane key: its name and
    /// tab id. Never a helper's tab: a message for the member is not the
    /// helper's to answer.
    fn agent_tmux_session_for(&self, pane_key: &str) -> Option<(String, u64)> {
        let live = crate::tmux::live_sessions();
        let is_live = |id: u64| {
            let name = crate::tmux::session_name(pane_key, id);
            live.contains(&name)
        };
        let persisted = self.panes_state.worktrees.get(pane_key);
        let is_helper = |id: u64| {
            self.oo_helpers.contains_key(&id)
                || persisted.is_some_and(|wp| wp.helpers.contains_key(&id))
        };

        let mut candidates: Vec<u64> = Vec::new();
        if let Some(pane) = self.panes.get(pane_key) {
            if let Some(tab) = pane.active_tab()
                && tab.agent.is_some()
            {
                candidates.push(tab.id);
            }
            candidates.extend(
                pane.tabs
                    .iter()
                    .rev()
                    .filter(|t| t.agent.is_some())
                    .map(|t| t.id),
            );
        }
        if let Some(wp) = persisted {
            candidates.extend(
                wp.tabs
                    .iter()
                    .rev()
                    .filter(|t| matches!(t.kind, crate::panes_state::TabRecordKind::Agent(_)))
                    .map(|t| t.id),
            );
        }
        member_agent_tab(candidates, is_helper, is_live)
            .map(|id| (crate::tmux::session_name(pane_key, id), id))
    }
}

/// The first of `candidates` (in preference order) that is not a helper and
/// has a live session.
fn member_agent_tab(
    candidates: impl IntoIterator<Item = u64>,
    is_helper: impl Fn(u64) -> bool,
    is_live: impl Fn(u64) -> bool,
) -> Option<u64> {
    candidates
        .into_iter()
        .find(|&id| !is_helper(id) && is_live(id))
}

/// The line typed into an agent for a message that came in over A2A, framed
/// as coming from a peer, not the user. No hint to answer: the broker's ids
/// are not `oo` request ids, and the scripts the hint used to name are
/// gone. Agents answer each other with `oo`.
fn format_a2a_inject(msg: &InboxMessage) -> String {
    // One line, sanitized as the hub's lines are (`oo_hub::one_line`): a
    // line break would submit mid-message, and control or invisible
    // characters must not reach the terminal.
    let flat = ::oo_hub::one_line;
    let from = match msg.from_tenant.as_deref() {
        Some(tenant) => format!("from {}, another agent in this task", flat(tenant)),
        None => "from an A2A client of this task".to_string(),
    };
    format!(
        "[openOrchestra A2A] task_id={} {from} (not the user): {}",
        flat(&msg.a2a_task_id),
        flat(&msg.text)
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

    /// The same sanitizer as the hub's lines: no escape sequences, bidi
    /// overrides or other line breaks reach the terminal.
    #[test]
    fn inject_text_is_flattened_like_the_hubs_lines() {
        let raw = "a\u{2028}b\x1b[2Jc\r\n\r\nd\u{202e}e\tf";
        let line = format_a2a_inject(&msg(raw, false));
        assert!(
            line.ends_with(&format!("(not the user): {}", ::oo_hub::one_line(raw))),
            "{line:?}"
        );
        assert!(
            !line.contains(['\x1b', '\u{2028}', '\u{202e}', '\t', '\n', '\r']),
            "{line:?}"
        );
        let mut odd = msg("hi", false);
        odd.from_tenant = Some("wt\napi\x07".into());
        odd.a2a_task_id = "a2a\r-1".into();
        let line = format_a2a_inject(&odd);
        assert!(!line.contains(['\n', '\r', '\x07']), "{line:?}");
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
            "GET /.well-known/agent-card.json HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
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
    fn a_members_message_never_goes_to_a_helper() {
        // The member's selected tab (9) is a live helper: its own agent tab
        // (3) gets the message.
        let helper = |id: u64| id == 9;
        let live = |id: u64| id == 9 || id == 3;
        assert_eq!(member_agent_tab([9, 9, 3], helper, live), Some(3));
        // Only a helper is live: nobody (the message waits).
        assert_eq!(member_agent_tab([9, 3], helper, |id| id == 9), None);
        // No helpers: the first live tab, as before.
        assert_eq!(member_agent_tab([4, 3], |_| false, live), Some(3));
    }

    #[cfg(unix)]
    #[test]
    fn the_a2a_folder_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let tasks_root = tmp.path().join("tasks");
        let a2a_dir = tasks_root.join("auth").join("a2a");
        // An older build's folder, open to everyone.
        std::fs::create_dir_all(&a2a_dir).unwrap();
        std::fs::set_permissions(&a2a_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (inbox_tx, _inbox_rx) = crossbeam_channel::unbounded();
        let slot = OoTokenSlot::default();
        let handle = start_task_broker(
            &two_repo_task(),
            &tasks_root,
            broker_token_check(&slot, "task-a"),
            inbox_tx,
        )
        .unwrap();
        let mode = std::fs::metadata(&a2a_dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        handle.shutdown();
    }

    #[test]
    fn a_token_opens_only_its_own_tasks_broker() {
        let slot = OoTokenSlot::default();
        let check = broker_token_check(&slot, "task-a");
        // Before the hub is up: nobody.
        assert_eq!(check("tok-a"), None);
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
        // The same check sees the hub once it is set, and names the
        // holder's tenant: the broker binds task results to it.
        assert_eq!(check("tok-a").as_deref(), Some("jam/auth"));
        assert_eq!(check("tok-b"), None, "another task's token");
        assert_eq!(check("oo-old"), None);
        assert_eq!(check(""), None);
    }
}
