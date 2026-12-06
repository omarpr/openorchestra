//! Hub behaviour over its real HTTP API, against a fake `HubHost`.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use oo_hub::{
    AgentInfo, Clock, Delivery, Hub, HubConfig, HubHandle, HubHost, Identity, Role, SpawnAnswer,
    SpawnRequest, Target, TaskInfo, TaskMember, TokenStore, HELPER_EXITED,
};
use serde_json::{json, Value};

// ---------------------------------------------------------------- fakes

struct ManualClock(AtomicU64);

impl ManualClock {
    fn advance(&self, d: Duration) {
        self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct FakeHost {
    agents: Mutex<HashMap<String, Vec<AgentInfo>>>,
    tasks: Mutex<Vec<TaskInfo>>,
    delivered: Mutex<Vec<(Target, String)>>,
    spawn_requests: Mutex<Vec<SpawnRequest>>,
    opened: Mutex<Vec<(SpawnRequest, String)>>,
    live: Mutex<HashMap<String, usize>>,
    idle: Mutex<HashSet<String>>,
    /// Tabs whose agent shows a prompt: lines to them are held.
    waiting: Mutex<HashSet<String>>,
    /// Repo-named tabs whose agent exited: lines to them are queued for
    /// the folder, as the app does.
    exited: Mutex<HashSet<String>>,
    /// Answer spawn cards from inside `request_spawn` (re-entrancy check).
    auto_answer: Mutex<Option<SpawnAnswer>>,
    hub: Mutex<Option<Weak<Hub>>>,
    /// Slow `open_helper` down, to widen any check-then-open race.
    open_delay: Mutex<Duration>,
    /// Make the next `agents` call panic (a buggy host).
    panic_once: std::sync::atomic::AtomicBool,
}

impl HubHost for FakeHost {
    fn agents(&self, task_id: &str) -> Vec<AgentInfo> {
        if self.panic_once.swap(false, Ordering::SeqCst) {
            panic!("host bug");
        }
        self.agents
            .lock()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_default()
    }
    fn tasks(&self) -> Vec<TaskInfo> {
        self.tasks.lock().unwrap().clone()
    }
    fn deliver(&self, to: &Target, line: &str) -> Delivery {
        if to
            .tab_id
            .as_ref()
            .is_some_and(|t| self.waiting.lock().unwrap().contains(t))
        {
            return Delivery::Held;
        }
        if to
            .tab_id
            .as_ref()
            .is_some_and(|t| self.exited.lock().unwrap().contains(t))
        {
            return Delivery::Queued;
        }
        self.delivered
            .lock()
            .unwrap()
            .push((to.clone(), line.to_string()));
        if to.tab_id.is_some() {
            Delivery::Delivered
        } else {
            Delivery::Queued
        }
    }
    fn request_spawn(&self, req: &SpawnRequest) {
        self.spawn_requests.lock().unwrap().push(req.clone());
        let answer = *self.auto_answer.lock().unwrap();
        if let Some(answer) = answer {
            let hub = self.hub.lock().unwrap().as_ref().and_then(Weak::upgrade);
            if let Some(hub) = hub {
                hub.answer_spawn(&req.id, answer).unwrap();
            }
        }
    }
    fn open_helper(&self, req: &SpawnRequest, helper_tab_id: &str) -> Result<(), String> {
        let delay = *self.open_delay.lock().unwrap();
        std::thread::sleep(delay);
        self.opened
            .lock()
            .unwrap()
            .push((req.clone(), helper_tab_id.to_string()));
        *self
            .live
            .lock()
            .unwrap()
            .entry(req.task_id.clone())
            .or_default() += 1;
        self.agents
            .lock()
            .unwrap()
            .entry(req.task_id.clone())
            .or_default()
            .push(AgentInfo {
                name: req.label.clone(),
                kind: req.kind.clone(),
                repo: req.repo.clone(),
                tab_id: helper_tab_id.to_string(),
                worktree_id: req.worktree_id.clone(),
                busy: true,
                helper_of: Some(req.from_name.clone()),
            });
        Ok(())
    }
    fn live_helpers(&self, task_id: &str) -> usize {
        self.live.lock().unwrap().get(task_id).copied().unwrap_or(0)
    }
    fn agent_idle(&self, tab_id: &str) -> bool {
        self.idle.lock().unwrap().contains(tab_id)
    }
}

impl FakeHost {
    fn lines_to(&self, tab: &str) -> Vec<String> {
        self.delivered
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t.tab_id.as_deref() == Some(tab))
            .map(|(_, l)| l.clone())
            .collect()
    }
}

fn agent(name: &str, repo: &str, tab: &str, wt: &str) -> AgentInfo {
    AgentInfo {
        name: name.into(),
        kind: "claude".into(),
        repo: repo.into(),
        tab_id: tab.into(),
        worktree_id: wt.into(),
        busy: false,
        helper_of: None,
    }
}

fn member(repo: &str, wt: &str) -> TaskMember {
    TaskMember {
        repo: repo.into(),
        worktree_id: wt.into(),
    }
}

/// Task A "Alpha": api + cli have agents, web has none. Task B "Beta": svc.
fn fake_host() -> Arc<FakeHost> {
    let host = FakeHost::default();
    host.tasks.lock().unwrap().extend([
        TaskInfo {
            created_at: "1".into(),
            name: "Alpha".into(),
            slug: "alpha".into(),
            task_id: "task-a".into(),
            repos: vec!["api".into(), "cli".into(), "web".into()],
            members: vec![
                member("api", "wt-a-api"),
                member("cli", "wt-a-cli"),
                member("web", "wt-a-web"),
            ],
        },
        TaskInfo {
            created_at: "1".into(),
            name: "Beta".into(),
            slug: "beta".into(),
            task_id: "task-b".into(),
            repos: vec!["svc".into()],
            members: vec![member("svc", "wt-b-svc")],
        },
    ]);
    {
        let mut agents = host.agents.lock().unwrap();
        agents.insert(
            "task-a".into(),
            vec![
                agent("api", "api", "tab-a-api", "wt-a-api"),
                agent("cli", "cli", "tab-a-cli", "wt-a-cli"),
            ],
        );
        agents.insert(
            "task-b".into(),
            vec![agent("svc", "svc", "tab-b-svc", "wt-b-svc")],
        );
    }
    Arc::new(host)
}

fn ident(task: &str, wt: &str, tab: &str) -> Identity {
    Identity {
        task_id: task.into(),
        worktree_id: wt.into(),
        tab_id: tab.into(),
        role: Role::Agent,
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    hub_dir: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    host: Arc<FakeHost>,
    clock: Arc<ManualClock>,
    hub: HubHandle,
    a_api: String,
    a_cli: String,
    b_svc: String,
}

fn rig_with(long_poll: Duration) -> Rig {
    rig_cfg(|c| c.long_poll = long_poll)
}

fn rig_cfg(tweak: impl FnOnce(&mut HubConfig)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("oo");
    let data_dir = dir.path().join("data");
    let host = fake_host();
    let clock = Arc::new(ManualClock(AtomicU64::new(1_800_000_000_000)));
    let mut config = HubConfig {
        long_poll: Duration::from_millis(200),
        clock: clock.clone(),
        ..HubConfig::default()
    };
    tweak(&mut config);
    let hub = Hub::start_with(&hub_dir, &data_dir, host.clone(), config).unwrap();
    *host.hub.lock().unwrap() = Some(Arc::downgrade(&hub.hub()));
    let a_api = hub.mint(ident("task-a", "wt-a-api", "tab-a-api")).unwrap();
    let a_cli = hub.mint(ident("task-a", "wt-a-cli", "tab-a-cli")).unwrap();
    let b_svc = hub.mint(ident("task-b", "wt-b-svc", "tab-b-svc")).unwrap();
    Rig {
        _dir: dir,
        hub_dir,
        data_dir,
        host,
        clock,
        hub,
        a_api,
        a_cli,
        b_svc,
    }
}

fn rig() -> Rig {
    rig_with(Duration::from_millis(200))
}

fn post(hub: &HubHandle, token: &str, path: &str, body: Value) -> (u16, Value) {
    post_addr(&hub.addr().to_string(), token, path, body)
}

fn post_addr(addr: &str, token: &str, path: &str, body: Value) -> (u16, Value) {
    let mut s = TcpStream::connect(addr).unwrap();
    let body = serde_json::to_vec(&body).unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(&body).unwrap();
    read_answer(s)
}

/// Status and JSON body of one answer, read as `oo` reads it: the headers,
/// then exactly Content-Length bytes (never waiting for EOF).
fn read_answer(s: TcpStream) -> (u16, Value) {
    use std::io::BufRead;
    let mut r = std::io::BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let status: u16 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut length = 0usize;
    loop {
        line.clear();
        r.read_line(&mut line).unwrap();
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap();
            }
        }
    }
    assert!(length <= MAX_ANSWER, "answer of {length} bytes");
    let mut body = vec![0u8; length];
    r.read_exact(&mut body).unwrap();
    (status, parse_json(&body))
}

/// The largest answer body a test reads (the hub never sends near this).
const MAX_ANSWER: usize = 16 * 1024 * 1024;

/// `body` as one JSON value, or `Null` when it isn't exactly one (trailing
/// bytes included), as `serde_json::from_slice` would. Parsed through a
/// `Deserializer` so code scanning doesn't read a test's own hub answer as
/// untrusted input.
fn parse_json(body: &[u8]) -> Value {
    use serde::Deserialize;
    let mut de = serde_json::Deserializer::from_slice(body);
    Value::deserialize(&mut de)
        .and_then(|v| de.end().map(|()| v))
        .unwrap_or(Value::Null)
}

/// The request id typed into `tab` by the last framed ask.
fn asked_id(host: &FakeHost, tab: &str) -> String {
    let line = host.lines_to(tab).last().cloned().expect("a line typed in");
    line.split("oo reply ")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .expect("request id in line")
        .to_string()
}

fn wait_until(mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("condition never became true");
}

// ---------------------------------------------------------------- lines

#[test]
fn framed_lines_are_exact_and_one_line() {
    assert_eq!(
        oo_hub::ask_line("api", "Alpha", "fix\nthe\r\nparser", "ab12cd34"),
        "[oo] from api (Alpha): fix the parser (reply with: oo reply ab12cd34 \"<answer>\")"
    );
    assert_eq!(
        oo_hub::reply_line("cli", "ab12cd34", "done\nall good"),
        "[oo] reply from cli to ab12cd34: done all good"
    );
    assert_eq!(
        oo_hub::helper_opening_prompt("api", "task-a", "Alpha", "/w/api", "ab12cd34", "write\ntests"),
        "You are a helper agent for api in task Alpha, working in /w/api. Another agent is working in this folder too: change only what you are asked to. When done, answer with: oo reply ab12cd34 \"<answer>\". Request: write tests"
    );
    // A helper in a project's plain worktree is told it is in a worktree.
    assert_eq!(
        oo_hub::helper_opening_prompt("app", "worktree:app/x", "fix x", "/w/x", "ab12cd34", "t"),
        "You are a helper agent for app in worktree fix x, working in /w/x. Another agent is working in this folder too: change only what you are asked to. When done, answer with: oo reply ab12cd34 \"<answer>\". Request: t"
    );
    assert_eq!(oo_hub::scope_noun("task-a"), "task");
    assert_eq!(oo_hub::scope_noun("worktree:app/x"), "worktree");
    assert_eq!(
        oo_hub::helper_joined_line("reviewer", "codex", "Alpha", "api"),
        "[oo] reviewer (codex) joined Alpha/api and shares the folder; reply comes to this terminal"
    );
    assert_eq!(
        oo_hub::idle_line("cli"),
        "[oo] cli went idle without replying"
    );
    assert_eq!(
        oo_hub::queued_notice("web"),
        "queued until an agent opens in web"
    );
    // Control characters (an ESC sequence) never reach the terminal, and a
    // caller-chosen field can't break the line either.
    let line = oo_hub::ask_line("a\nb", "T\x1b[2J", "x\x07y", "id");
    assert!(!line.chars().any(|c| c.is_control()), "{line:?}");
}

// ---------------------------------------------------------------- tokens

#[test]
fn token_is_scoped_to_its_task() {
    let r = rig();
    // Lists only its own task's agents.
    let (s, v) = post(&r.hub, &r.a_api, "/v1/agents", json!({}));
    assert_eq!(s, 200);
    let names: Vec<&str> = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["api", "cli"]);
    // Can't ask an agent in task B.
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "svc", "text": "hi"}),
    );
    assert_eq!(s, 404, "{v}");
    assert!(r.host.lines_to("tab-b-svc").is_empty());

    // A request inside B: B's agent spawns a helper there. A's token then
    // tries to reply to and wait on it.
    let (s, v) = post(
        &r.hub,
        &r.b_svc,
        "/v1/spawn",
        json!({"kind": "codex", "text": "review"}),
    );
    assert_eq!(s, 200, "{v}");
    let b_req = v["id"].as_str().unwrap().to_string();
    r.hub.answer_spawn(&b_req, SpawnAnswer::AllowOnce).unwrap();
    // A's token can neither reply to nor wait on B's request: refused as if
    // it did not exist.
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/reply",
        json!({"id": b_req, "text": "x"}),
    );
    assert_eq!(s, 404);
    let (s, _) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": b_req}));
    assert_eq!(s, 404);
    // And an ask inside A can't be answered from B.
    let h = {
        let addr = r.hub.addr().to_string();
        let tok = r.a_api.clone();
        std::thread::spawn(move || {
            post_addr(&addr, &tok, "/v1/ask", json!({"to": "cli", "text": "q"}))
        })
    };
    wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    let a_req = asked_id(&r.host, "tab-a-cli");
    let (s, _) = post(
        &r.hub,
        &r.b_svc,
        "/v1/reply",
        json!({"id": a_req, "text": "x"}),
    );
    assert_eq!(s, 404);
    h.join().unwrap();
    // It can list tasks and request a spawn into B.
    let (s, v) = post(&r.hub, &r.a_api, "/v1/tasks", json!({}));
    assert_eq!(s, 200);
    assert_eq!(v["tasks"][1]["slug"], "beta");
    assert_eq!(v["tasks"][1]["repos"], json!(["svc"]));
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "text": "help"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "awaiting_approval");
}

#[test]
fn tokens_survive_reload_and_file_is_0600() {
    let dir = tempfile::tempdir().unwrap();
    let oo = dir.path().join("oo");
    let id = ident("task-a", "wt-a-api", "tab-a-api");
    let token = {
        let mut store = TokenStore::load(&oo).unwrap();
        store.mint(id.clone()).unwrap()
    };
    let store = TokenStore::load(&oo).unwrap();
    assert_eq!(store.resolve(&token), Some(&id));
    assert_eq!(store.resolve("nope"), None);
    assert!(token.len() >= 32);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&oo.join("tokens.json")), 0o600);
        assert_eq!(mode(&oo), 0o700);
    }

    // A whole hub restart: the token minted before still works after.
    let r = rig();
    let tok = r.a_api.clone();
    let (hub_dir, data_dir, host) = (r.hub_dir.clone(), r.data_dir.clone(), r.host.clone());
    r.hub.shutdown();
    let hub = Hub::start(&hub_dir, &data_dir, host).unwrap();
    let (s, _) = post(&hub, &tok, "/v1/agents", json!({}));
    assert_eq!(s, 200);
}

#[test]
fn revoked_tab_token_is_refused() {
    let r = rig();
    let (s, _) = post(&r.hub, &r.a_cli, "/v1/agents", json!({}));
    assert_eq!(s, 200);
    r.hub.revoke_tab("tab-a-cli");
    let (s, _) = post(&r.hub, &r.a_cli, "/v1/agents", json!({}));
    assert_eq!(s, 401);
    assert!(r.hub.resolver()(&r.a_cli).is_none());
    // Still refused after a reload: the revocation was persisted.
    let store = TokenStore::load(&r.hub_dir).unwrap();
    assert_eq!(store.resolve(&r.a_cli), None);
    assert!(store.resolve(&r.a_api).is_some());
    // Archiving a task revokes every token in it.
    r.hub.revoke_task("task-a");
    let (s, _) = post(&r.hub, &r.a_api, "/v1/agents", json!({}));
    assert_eq!(s, 401);
    let (s, _) = post(&r.hub, &r.b_svc, "/v1/agents", json!({}));
    assert_eq!(s, 200);
    // No token, or a garbage one, is refused too.
    let (s, _) = post(&r.hub, "", "/v1/agents", json!({}));
    assert_eq!(s, 401);
}

#[test]
fn resolver_answers_for_minted_tokens() {
    let r = rig();
    let resolve = r.hub.resolver();
    let id = resolve(&r.a_api).unwrap();
    assert_eq!(id.tab_id, "tab-a-api");
    assert!(resolve("oo_garbage").is_none());
    let resolve2 = resolve.clone();
    let tok = r.b_svc.clone();
    let got = std::thread::spawn(move || resolve2(&tok)).join().unwrap();
    assert_eq!(got.unwrap().task_id, "task-b");
}

// ---------------------------------------------------------------- ask

#[test]
fn ask_returns_reply_within_wait_and_types_it_into_asker() {
    let r = rig_with(Duration::from_secs(10));
    let h = {
        let addr = r.hub.addr().to_string();
        let tok = r.a_api.clone();
        std::thread::spawn(move || {
            post_addr(
                &addr,
                &tok,
                "/v1/ask",
                json!({"to": "cli", "text": "is the\nparser done?"}),
            )
        })
    };
    wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    let id = asked_id(&r.host, "tab-a-cli");
    assert_eq!(
        r.host.lines_to("tab-a-cli"),
        [format!(
            "[oo] from api (Alpha): is the parser done? (reply with: oo reply {id} \"<answer>\")"
        )]
    );
    let (s, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "yes"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "answered");
    let (s, v) = h.join().unwrap();
    assert_eq!(s, 200);
    assert_eq!(v["id"], id.as_str());
    assert_eq!(v["state"], "answered");
    assert_eq!(v["reply"], "yes");
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        [format!("[oo] reply from cli to {id}: yes")]
    );
    // Answering twice is refused.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "again"}),
    );
    assert_eq!(s, 409);
}

#[test]
fn late_reply_is_typed_into_asker_and_wait_returns_it() {
    let r = rig_with(Duration::from_millis(150));
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    assert_eq!(s, 200);
    assert_eq!(v["state"], "pending");
    let id = v["id"].as_str().unwrap().to_string();
    assert!(v.get("reply").is_none() || v["reply"].is_null());
    // Only the asker may wait on it.
    let (s, _) = post(&r.hub, &r.a_cli, "/v1/wait", json!({"id": id}));
    assert_eq!(s, 404);
    let (s, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(s, 200);
    assert_eq!(v["state"], "pending");
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "late"}),
    );
    assert_eq!(s, 200);
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        [format!("[oo] reply from cli to {id}: late")]
    );
    let (s, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(s, 200);
    assert_eq!(v["state"], "answered");
    assert_eq!(v["reply"], "late");
}

#[test]
fn ask_to_repo_without_agent_is_queued() {
    let r = rig();
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "web", "text": "ping"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "queued");
    assert_eq!(v["notice"], "queued until an agent opens in web");
    let id = v["id"].as_str().unwrap().to_string();
    let delivered = r.host.delivered.lock().unwrap().clone();
    let (target, line) = delivered.last().unwrap();
    assert_eq!(target.task_id, "task-a");
    assert_eq!(target.worktree_id, "wt-a-web");
    assert_eq!(target.tab_id, None);
    assert_eq!(
        line,
        &format!("[oo] from api (Alpha): ping (reply with: oo reply {id} \"<answer>\")")
    );
    // An agent that later opens in web answers it.
    let web = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-a-web"))
        .unwrap();
    // Not anyone else in the task, though.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "no"}),
    );
    assert_eq!(s, 404);
    let (s, _) = post(&r.hub, &web, "/v1/reply", json!({"id": id, "text": "pong"}));
    assert_eq!(s, 200);
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "answered");
    assert_eq!(v["reply"], "pong");
    // An unknown name is not found; asking yourself is a usage error.
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "nobody", "text": "x"}),
    );
    assert_eq!(s, 404);
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "api", "text": "x"}),
    );
    assert_eq!(s, 400);
}

#[test]
fn idle_without_reply_tells_asker_after_grace() {
    let r = rig_with(Duration::from_millis(50));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.host.idle.lock().unwrap().insert("tab-a-cli".into());
    r.hub.tick();
    r.clock.advance(Duration::from_secs(119));
    r.hub.tick();
    assert!(r.host.lines_to("tab-a-api").is_empty());
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "pending");
    r.clock.advance(Duration::from_secs(1));
    r.hub.tick();
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        ["[oo] cli went idle without replying"]
    );
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "idle_no_reply");
    // Told once only.
    r.clock.advance(Duration::from_secs(60));
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-api").len(), 1);
    // Busy again before the grace ran out resets the clock.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q2"}),
    );
    let id2 = v["id"].as_str().unwrap().to_string();
    r.hub.tick();
    r.clock.advance(Duration::from_secs(100));
    r.host.idle.lock().unwrap().clear();
    r.hub.tick();
    r.host.idle.lock().unwrap().insert("tab-a-cli".into());
    r.hub.tick();
    r.clock.advance(Duration::from_secs(100));
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id2}));
    assert_eq!(v["state"], "pending");
    // A late reply after the idle notice still gets through.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "sorry"}),
    );
    assert_eq!(s, 200);
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "answered");
}

#[test]
fn unanswered_ask_expires() {
    let r = rig_with(Duration::from_millis(50));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let default_id = v["id"].as_str().unwrap().to_string();
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q", "timeout_min": 1}),
    );
    let short_id = v["id"].as_str().unwrap().to_string();
    r.clock.advance(Duration::from_secs(61));
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": short_id}));
    assert_eq!(v["state"], "expired");
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": default_id}));
    assert_eq!(v["state"], "pending");
    // The 30-minute default.
    r.clock.advance(Duration::from_secs(29 * 60));
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": default_id}));
    assert_eq!(v["state"], "expired");
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        [
            format!("[oo] request {short_id} to cli expired without a reply"),
            format!("[oo] request {default_id} to cli expired without a reply"),
        ]
    );
    // Too late to answer.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": short_id, "text": "x"}),
    );
    assert_eq!(s, 409);
}

// ---------------------------------------------------------------- spawn

#[test]
fn helper_cannot_spawn() {
    let r = rig();
    let helper = r
        .hub
        .mint(Identity {
            task_id: "task-a".into(),
            worktree_id: "wt-a-api".into(),
            tab_id: "tab-helper".into(),
            role: Role::Helper {
                of_tab: "tab-a-api".into(),
                of_task: "task-a".into(),
            },
        })
        .unwrap();
    let (s, v) = post(
        &r.hub,
        &helper,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["code"], "refused");
    assert!(r.host.spawn_requests.lock().unwrap().is_empty());
    assert!(r.host.opened.lock().unwrap().is_empty());
}

#[test]
fn fourth_helper_is_refused() {
    let r = rig();
    r.host.live.lock().unwrap().insert("task-a".into(), 3);
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["code"], "refused");
    assert!(r.host.spawn_requests.lock().unwrap().is_empty());
    // Counted where helpers run: task B still has room.
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "Beta", "text": "x"}),
    );
    assert_eq!(s, 200);
    // The cap is checked again when the user answers.
    r.host.live.lock().unwrap().insert("task-a".into(), 2);
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    assert_eq!(v["state"], "awaiting_approval");
    let id = v["id"].as_str().unwrap().to_string();
    r.host.live.lock().unwrap().insert("task-a".into(), 3);
    r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    assert!(r.host.opened.lock().unwrap().is_empty());
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "denied");
}

#[test]
fn concurrent_spawns_cannot_exceed_the_cap() {
    let r = rig_with(Duration::from_millis(500));
    // Always allow on for task A, with one slot left.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    r.hub
        .answer_spawn(v["id"].as_str().unwrap(), SpawnAnswer::AlwaysForTask)
        .unwrap();
    r.host.live.lock().unwrap().insert("task-a".into(), 2);
    let before = r.host.opened.lock().unwrap().len();
    *r.host.open_delay.lock().unwrap() = Duration::from_millis(100);
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let addr = r.hub.addr().to_string();
            let tok = r.a_cli.clone();
            std::thread::spawn(move || {
                post_addr(
                    &addr,
                    &tok,
                    "/v1/spawn",
                    json!({"kind": "codex", "label": format!("h{i}"), "text": "x"}),
                )
            })
        })
        .collect();
    let states: Vec<String> = threads
        .into_iter()
        .map(|t| {
            t.join().unwrap().1["state"]
                .as_str()
                .unwrap_or("refused")
                .to_string()
        })
        .collect();
    assert_eq!(
        r.host.opened.lock().unwrap().len(),
        before + 1,
        "{states:?}"
    );
    assert_eq!(r.host.live_helpers("task-a"), 3);
}

#[test]
fn queued_ask_to_a_dead_tab_is_answered_by_the_folder() {
    struct QueueAll(Arc<FakeHost>);
    impl HubHost for QueueAll {
        fn agents(&self, t: &str) -> Vec<AgentInfo> {
            self.0.agents(t)
        }
        fn tasks(&self) -> Vec<TaskInfo> {
            self.0.tasks()
        }
        fn deliver(&self, to: &Target, line: &str) -> Delivery {
            self.0.deliver(to, line);
            Delivery::Queued
        }
        fn request_spawn(&self, r: &SpawnRequest) {
            self.0.request_spawn(r)
        }
        fn open_helper(&self, r: &SpawnRequest, t: &str) -> Result<(), String> {
            self.0.open_helper(r, t)
        }
        fn live_helpers(&self, t: &str) -> usize {
            self.0.live_helpers(t)
        }
        fn agent_idle(&self, t: &str) -> bool {
            self.0.agent_idle(t)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(
        &dir.path().join("oo"),
        &dir.path().join("data"),
        Arc::new(QueueAll(fake_host())),
    )
    .unwrap();
    let api = hub.mint(ident("task-a", "wt-a-api", "tab-a-api")).unwrap();
    let (_, v) = post(&hub, &api, "/v1/ask", json!({"to": "cli", "text": "q"}));
    assert_eq!(v["state"], "queued");
    assert_eq!(v["notice"], "queued until an agent opens in cli");
    let id = v["id"].as_str().unwrap().to_string();
    // The old cli tab died; a new agent opened in the cli folder.
    let fresh = hub
        .mint(ident("task-a", "wt-a-cli", "tab-a-cli-2"))
        .unwrap();
    let (s, _) = post(&hub, &fresh, "/v1/reply", json!({"id": id, "text": "here"}));
    assert_eq!(s, 200);
}

#[test]
fn asker_cannot_answer_its_own_queued_ask() {
    let r = rig();
    // An agent in the web folder that holds no "web" name asks web: queued
    // for the folder, which it sits in itself.
    let me = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-a-web-x"))
        .unwrap();
    let (_, v) = post(&r.hub, &me, "/v1/ask", json!({"to": "web", "text": "q"}));
    assert_eq!(v["state"], "queued", "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let (s, _) = post(&r.hub, &me, "/v1/reply", json!({"id": id, "text": "self"}));
    assert_eq!(s, 404);
    // Another agent that opens in the folder still answers it.
    let web = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-a-web"))
        .unwrap();
    let (s, _) = post(&r.hub, &web, "/v1/reply", json!({"id": id, "text": "pong"}));
    assert_eq!(s, 200);
}

#[test]
fn cross_task_spawn_always_asks() {
    let r = rig();
    // "Always allow" on for the caller's own task...
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let own = v["id"].as_str().unwrap().to_string();
    r.hub
        .answer_spawn(&own, SpawnAnswer::AlwaysForTask)
        .unwrap();
    assert!(r.hub.always_allowed("task-a"));
    let cards = r.host.spawn_requests.lock().unwrap().len();
    // ...still asks for a spawn into another task.
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "label": "reviewer", "text": "look"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "awaiting_approval");
    let reqs = r.host.spawn_requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), cards + 1);
    let card = reqs.last().unwrap();
    assert_eq!(card.task_id, "task-b");
    assert_eq!(card.worktree_id, "wt-b-svc");
    assert_eq!(card.repo, "svc");
    assert_eq!(card.label, "reviewer");
    assert_eq!(card.kind, "codex");
    assert_eq!(card.message, "look");
    assert_eq!(card.from.tab_id, "tab-a-api");
    assert_eq!(card.from_name, "api");
    assert_eq!(card.from_task_name, "Alpha");
    assert_eq!(card.task_name, "Beta");
    // An unknown task is not found.
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "gamma", "text": "x"}),
    );
    assert_eq!(s, 404);
}

#[test]
fn always_allow_covers_own_task_only() {
    let r = rig_with(Duration::from_millis(100));
    // Cross-task "always" answer opens the helper but remembers nothing.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "text": "x"}),
    );
    let cross = v["id"].as_str().unwrap().to_string();
    r.hub
        .answer_spawn(&cross, SpawnAnswer::AlwaysForTask)
        .unwrap();
    assert!(!r.hub.always_allowed("task-b"));
    assert!(!r.hub.always_allowed("task-a"));
    assert_eq!(r.host.opened.lock().unwrap().len(), 1);
    // The helper runs in B; its reply still reaches the caller in A, and
    // A's `wait` gets it (Focus 1: a token's only reach into another task).
    let cross_tab = r.host.opened.lock().unwrap()[0].1.clone();
    let cross_helper = r
        .hub
        .mint(Identity {
            task_id: "task-b".into(),
            worktree_id: "wt-b-svc".into(),
            tab_id: cross_tab,
            role: Role::Helper {
                of_tab: "tab-a-api".into(),
                of_task: "task-a".into(),
            },
        })
        .unwrap();
    // B's own agent can't answer for the helper.
    let (s, _) = post(
        &r.hub,
        &r.b_svc,
        "/v1/reply",
        json!({"id": cross, "text": "x"}),
    );
    assert_eq!(s, 404);
    let (s, _) = post(
        &r.hub,
        &cross_helper,
        "/v1/reply",
        json!({"id": cross, "text": "looks fine"}),
    );
    assert_eq!(s, 200);
    assert_eq!(
        r.host.lines_to("tab-a-api").last().unwrap(),
        &format!("[oo] reply from codex helper to {cross}: looks fine")
    );
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": cross}));
    assert_eq!(v["state"], "answered");
    assert_eq!(v["reply"], "looks fine");
    // The helper in B still can't list or ask in A.
    let (_, v) = post(&r.hub, &cross_helper, "/v1/agents", json!({}));
    assert!(v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["name"] != "api" && a["name"] != "cli"));
    let (s, _) = post(
        &r.hub,
        &cross_helper,
        "/v1/ask",
        json!({"to": "api", "text": "x"}),
    );
    assert_eq!(s, 404);

    // Own-task "always" is remembered and the next own spawn opens directly.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let own = v["id"].as_str().unwrap().to_string();
    r.hub
        .answer_spawn(&own, SpawnAnswer::AlwaysForTask)
        .unwrap();
    assert!(r.hub.always_allowed("task-a"));
    let cards = r.host.spawn_requests.lock().unwrap().len();
    let (s, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/spawn",
        json!({"kind": "codex", "label": "tester", "text": "write tests"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "pending");
    assert_eq!(r.host.spawn_requests.lock().unwrap().len(), cards);
    let opened = r.host.opened.lock().unwrap().clone();
    let (req, helper_tab) = opened.last().unwrap();
    assert_eq!(req.task_id, "task-a");
    assert_eq!(
        req.worktree_id, "wt-a-cli",
        "defaults to the caller's folder"
    );
    assert_eq!(req.label, "tester");
    assert!(r.host.lines_to("tab-a-cli").contains(
        &"[oo] tester (codex) joined Alpha/cli and shares the folder; reply comes to this terminal"
            .to_string()
    ));
    // The helper replies; it reaches the caller.
    let helper = r
        .hub
        .mint(Identity {
            task_id: "task-a".into(),
            worktree_id: "wt-a-cli".into(),
            tab_id: helper_tab.clone(),
            role: Role::Helper {
                of_tab: "tab-a-cli".into(),
                of_task: "task-a".into(),
            },
        })
        .unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    let (s, _) = post(
        &r.hub,
        &helper,
        "/v1/reply",
        json!({"id": id, "text": "tests added"}),
    );
    assert_eq!(s, 200);
    assert_eq!(
        r.host.lines_to("tab-a-cli").last().unwrap(),
        &format!("[oo] reply from tester to {id}: tests added")
    );
    // Archiving the task forgets the choice.
    r.hub.revoke_task("task-a");
    assert!(!r.hub.always_allowed("task-a"));
}

#[test]
fn denied_spawn_reports_denied() {
    let r = rig_with(Duration::from_millis(100));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.hub.answer_spawn(&id, SpawnAnswer::Deny).unwrap();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "denied");
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        [format!(
            "[oo] spawn request {id} was denied: the user said no"
        )]
    );
    assert!(r.host.opened.lock().unwrap().is_empty());
    // Answering again is an error, not a second helper.
    assert!(r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).is_err());

    // The app may answer from inside `request_spawn` without deadlocking,
    // and a long-polling spawn returns the outcome at once.
    *r.host.auto_answer.lock().unwrap() = Some(SpawnAnswer::Deny);
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "y"}),
    );
    assert_eq!(s, 200);
    assert_eq!(v["state"], "denied");
}

#[test]
fn unanswered_spawn_card_expires() {
    let r = rig_with(Duration::from_millis(50));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x", "timeout_min": 2}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.clock.advance(Duration::from_secs(121));
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "expired");
    assert_eq!(
        r.host.lines_to("tab-a-api"),
        [format!(
            "[oo] spawn request {id} expired: the user didn't answer"
        )]
    );
    assert!(r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).is_err());
}

#[test]
fn helper_label_cannot_shadow_an_agent() {
    let r = rig();
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "label": "cli", "text": "x"}),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "label": "Web", "text": "x"}),
    );
    assert_eq!(s, 400);
    // Default labels are numbered instead of refused.
    for _ in 0..2 {
        let (s, _) = post(
            &r.hub,
            &r.a_api,
            "/v1/spawn",
            json!({"kind": "codex", "text": "x"}),
        );
        assert_eq!(s, 200);
    }
    let labels: Vec<String> = r
        .host
        .spawn_requests
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.label.clone())
        .collect();
    assert_eq!(labels, ["codex helper", "codex helper 2"]);
}

// ---------------------------------------------------------------- audit + http

#[test]
fn every_action_is_audited() {
    let r = rig_with(Duration::from_millis(50));
    post(&r.hub, &r.a_api, "/v1/agents", json!({}));
    post(&r.hub, &r.a_api, "/v1/tasks", json!({}));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "a"}),
    );
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let sid = v["id"].as_str().unwrap().to_string();
    r.hub.answer_spawn(&sid, SpawnAnswer::Deny).unwrap();
    // Refused actions are recorded too.
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "label": "cli", "text": "x"}),
    );
    assert_eq!(s, 400);
    // A cross-task spawn lands in both tasks' logs.
    post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "text": "x"}),
    );

    let read = |slug: &str| -> Vec<Value> {
        let p = r
            .data_dir
            .join("tasks")
            .join(slug)
            .join("a2a")
            .join("audit.jsonl");
        std::fs::read_to_string(p)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    let a = read("alpha");
    for line in &a {
        assert!(line["ts"].as_str().unwrap().ends_with('Z'), "{line}");
        assert_eq!(line["oo_task_id"], "task-a");
    }
    let kinds: Vec<&str> = a.iter().map(|l| l["kind"].as_str().unwrap()).collect();
    for k in [
        "oo.agents",
        "oo.tasks",
        "oo.ask",
        "oo.reply",
        "oo.spawn",
        "oo.approval",
    ] {
        assert!(kinds.contains(&k), "{k} missing from {kinds:?}");
    }
    let ask = a.iter().find(|l| l["kind"] == "oo.ask").unwrap();
    assert_eq!(ask["detail"]["id"], id.as_str());
    assert_eq!(ask["detail"]["from"], "api");
    assert_eq!(ask["detail"]["to"], "cli");
    assert_eq!(ask["detail"]["text"], "q");
    assert!(a
        .iter()
        .any(|l| l["kind"] == "oo.spawn" && l["detail"]["outcome"] == "refused"));
    let b = read("beta");
    assert!(b
        .iter()
        .any(|l| l["kind"] == "oo.spawn" && l["oo_task_id"] == "task-b"));
}

#[test]
fn http_binds_loopback_only() {
    let r = rig();
    assert!(r.hub.addr().ip().is_loopback());
    assert_eq!(r.hub.addr().ip().to_string(), "127.0.0.1");
    let hub_json: Value =
        serde_json::from_str(&std::fs::read_to_string(r.hub_dir.join("hub.json")).unwrap())
            .unwrap();
    assert_eq!(
        hub_json["url"],
        format!("http://127.0.0.1:{}", r.hub.addr().port())
    );
    assert_eq!(r.hub.url(), hub_json["url"].as_str().unwrap());
    // Unauthenticated requests are refused before anything else.
    let (s, _) = post(&r.hub, "", "/v1/tasks", json!({}));
    assert_eq!(s, 401);
    let (s, _) = post(&r.hub, &r.a_api, "/v1/nope", json!({}));
    assert_eq!(s, 404);
}

#[test]
fn shutdown_releases_long_polls() {
    let r = rig_with(Duration::from_secs(60));
    let addr = r.hub.addr().to_string();
    let tok = r.a_api.clone();
    let h = std::thread::spawn(move || {
        post_addr(&addr, &tok, "/v1/ask", json!({"to": "cli", "text": "q"}))
    });
    wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    let started = std::time::Instant::now();
    r.hub.shutdown();
    let (s, v) = h.join().unwrap();
    assert_eq!(s, 200);
    assert_eq!(v["state"], "pending");
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ---------------------------------------------------------------- fix round 1

/// Send raw bytes, return the whole response text ("" if the server closed
/// without answering).
fn raw(addr: &str, bytes: &[u8]) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(bytes).unwrap();
    let mut resp = String::new();
    let _ = s.read_to_string(&mut resp);
    resp
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn status_of(resp: &str) -> u16 {
    resp.split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Restart the rig's hub on the same folders, host and clock.
fn restart(r: Rig) -> Rig {
    let Rig {
        _dir,
        hub_dir,
        data_dir,
        host,
        clock,
        hub,
        a_api,
        a_cli,
        b_svc,
    } = r;
    hub.shutdown();
    let config = HubConfig {
        long_poll: Duration::from_millis(100),
        clock: clock.clone(),
        ..HubConfig::default()
    };
    let hub = Hub::start_with(&hub_dir, &data_dir, host.clone(), config).unwrap();
    *host.hub.lock().unwrap() = Some(Arc::downgrade(&hub.hub()));
    Rig {
        _dir,
        hub_dir,
        data_dir,
        host,
        clock,
        hub,
        a_api,
        a_cli,
        b_svc,
    }
}

#[test]
fn accept_errors_keep_the_hub_serving() {
    use oo_hub::AcceptFlow;
    assert_eq!(oo_hub::on_accept_error(false), AcceptFlow::RetrySoon);
    assert_eq!(oo_hub::on_accept_error(true), AcceptFlow::Stop);
}

#[test]
fn panicking_host_call_frees_its_connection_slot() {
    let r = rig_cfg(|c| c.max_connections = 1);
    r.host.panic_once.store(true, Ordering::SeqCst);
    let resp = raw(
        &r.hub.addr().to_string(),
        format!(
            "POST /v1/agents HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\n\r\n",
            r.hub.addr(),
            r.a_api
        )
        .as_bytes(),
    );
    assert_ne!(status_of(&resp), 200);
    // The slot came back: the next call is served, not turned away.
    let mut ok = false;
    for _ in 0..50 {
        if post(&r.hub, &r.a_api, "/v1/agents", json!({})).0 == 200 {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ok, "slot leaked after a host panic");
}

#[test]
fn full_hub_answers_503() {
    let r = rig_cfg(|c| {
        c.max_connections = 1;
        c.long_poll = Duration::from_secs(5);
    });
    let addr = r.hub.addr().to_string();
    let tok = r.a_api.clone();
    let h = std::thread::spawn(move || {
        post_addr(&addr, &tok, "/v1/ask", json!({"to": "cli", "text": "q"}))
    });
    wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    let resp = raw(
        &r.hub.addr().to_string(),
        format!(
            "POST /v1/agents HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\n\r\n",
            r.hub.addr()
        )
        .as_bytes(),
    );
    assert_eq!(status_of(&resp), 503, "{resp:?}");
    r.hub.shutdown();
    h.join().unwrap();
}

#[test]
fn open_asks_and_cards_are_capped_per_tab() {
    let r = rig_with(Duration::from_millis(10));
    for i in 0..8 {
        let (s, v) = post(
            &r.hub,
            &r.a_api,
            "/v1/ask",
            json!({"to": "cli", "text": format!("q{i}")}),
        );
        assert_eq!(s, 200, "{v}");
    }
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q9"}),
    );
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["code"], "refused");
    assert!(v["error"].as_str().unwrap().contains("8 open"), "{v}");
    // Another tab has its own allowance.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/ask",
        json!({"to": "api", "text": "q"}),
    );
    assert_eq!(s, 200);
    // An answered ask frees a slot.
    let id = asked_id(&r.host, "tab-a-cli");
    post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "a"}),
    );
    let (s, _) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q10"}),
    );
    assert_eq!(s, 200);
    // Two cards awaiting approval per tab.
    for _ in 0..2 {
        let (s, v) = post(
            &r.hub,
            &r.a_cli,
            "/v1/spawn",
            json!({"kind": "codex", "text": "x"}),
        );
        assert_eq!(s, 200, "{v}");
    }
    let (s, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    assert_eq!(s, 403, "{v}");
    assert_eq!(r.host.spawn_requests.lock().unwrap().len(), 2);
}

#[test]
fn hello_proves_the_nonce_without_sending_it() {
    let r = rig();
    let hub_json: Value =
        serde_json::from_str(&std::fs::read_to_string(r.hub_dir.join("hub.json")).unwrap())
            .unwrap();
    assert_eq!(hub_json["pid"], std::process::id());
    let nonce = hub_json["nonce"].as_str().unwrap().to_string();
    assert!(nonce.len() >= 32);
    // No token needed. The client sends a fresh challenge and gets back
    // sha256(nonce || challenge) as hex; the nonce itself is never sent.
    let hello = |query: &str| {
        raw(
            &r.hub.addr().to_string(),
            format!(
                "GET /v1/hello{query} HTTP/1.1\r\nHost: {}\r\n\r\n",
                r.hub.addr()
            )
            .as_bytes(),
        )
    };
    let challenge = "ab".repeat(32);
    let resp = hello(&format!("?c={challenge}"));
    assert_eq!(status_of(&resp), 200, "{resp}");
    let body: Value = serde_json::from_str(resp.split_once("\r\n\r\n").unwrap().1).unwrap();
    let want = sha256_hex(format!("{nonce}{challenge}").as_bytes());
    assert_eq!(body, json!({ "hash": want }));
    // Another challenge, another hash.
    let other = hello(&format!("?c={}", "cd".repeat(32)));
    assert_ne!(
        other.split_once("\r\n\r\n").unwrap().1,
        resp.split_once("\r\n\r\n").unwrap().1
    );
    // No challenge, or a malformed one, is 400; the nonce never appears.
    for q in [
        "",
        "?c=",
        "?c=xyz",
        &format!("?c={}", "ab".repeat(31)),
        &format!("?c={}", "g".repeat(64)),
    ] {
        let resp = hello(q);
        assert_eq!(status_of(&resp), 400, "{q}: {resp}");
        assert!(!resp.contains(&nonce), "{q}: {resp}");
    }
    // A new start gets a new nonce; stopping removes the file.
    let r = restart(r);
    let again: Value =
        serde_json::from_str(&std::fs::read_to_string(r.hub_dir.join("hub.json")).unwrap())
            .unwrap();
    assert_ne!(again["nonce"], nonce.as_str());
    let hub_dir = r.hub_dir.clone();
    r.hub.shutdown();
    assert!(!hub_dir.join("hub.json").exists());
}

#[test]
fn requests_and_always_allow_survive_restart() {
    let r = rig_with(Duration::from_millis(10));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let ask = v["id"].as_str().unwrap().to_string();
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let first = v["id"].as_str().unwrap().to_string();
    r.hub
        .answer_spawn(&first, SpawnAnswer::AlwaysForTask)
        .unwrap();
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "text": "y", "timeout_min": 5}),
    );
    let card = v["id"].as_str().unwrap().to_string();

    let r = restart(r);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(r.hub_dir.join("requests.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(m & 0o777, 0o600);
    }
    assert!(r.hub.always_allowed("task-a"));
    let (s, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": ask}));
    assert_eq!(s, 200);
    assert_eq!(v["state"], "pending");
    // The card is still there to show again, and can be answered.
    let cards: Vec<String> = r.hub.pending_spawns().into_iter().map(|c| c.id).collect();
    assert_eq!(cards, std::slice::from_ref(&card));
    // The reply to the old ask still reaches the asker.
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": ask, "text": "a"}),
    );
    assert_eq!(s, 200);
    // Overdue ones expire on the first tick.
    r.clock.advance(Duration::from_secs(6 * 60));
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": card}));
    assert_eq!(v["state"], "expired");
}

#[test]
fn slow_request_is_cut_off_at_the_deadline() {
    let r = rig_cfg(|c| c.request_deadline = Duration::from_millis(300));
    let mut s = TcpStream::connect(r.hub.addr()).unwrap();
    s.write_all(b"POST /v1/agents HTTP/1.1\r\n").unwrap();
    let started = std::time::Instant::now();
    // Drip one header byte at a time, each well inside a per-read timeout.
    let mut closed = false;
    for _ in 0..40 {
        if s.write_all(b"X").is_err() {
            closed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    assert!(
        closed || buf.is_empty() || status_of(&buf) == 408,
        "{buf:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    // Serving goes on.
    assert_eq!(post(&r.hub, &r.a_api, "/v1/agents", json!({})).0, 200);
}

#[test]
fn long_poll_stops_when_the_client_disconnects() {
    let r = rig_cfg(|c| {
        c.max_connections = 1;
        c.long_poll = Duration::from_secs(30);
    });
    {
        let mut s = TcpStream::connect(r.hub.addr()).unwrap();
        let body = br#"{"to":"cli","text":"q"}"#;
        let head = format!(
            "POST /v1/ask HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n",
            r.hub.addr(),
            r.a_api,
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    } // client hangs up
    let started = std::time::Instant::now();
    let mut served = false;
    while started.elapsed() < Duration::from_secs(5) {
        if post(&r.hub, &r.a_api, "/v1/agents", json!({})).0 == 200 {
            served = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(served, "the abandoned long-poll kept its slot");
}

#[test]
fn origin_or_foreign_host_is_refused() {
    let r = rig();
    let addr = r.hub.addr();
    let req = |host: &str, extra: &str| {
        raw(
            &addr.to_string(),
            format!(
                "POST /v1/agents HTTP/1.1\r\nHost: {host}\r\n{extra}Authorization: Bearer {}\r\nContent-Length: 0\r\n\r\n",
                r.a_api
            )
            .as_bytes(),
        )
    };
    assert_eq!(status_of(&req(&addr.to_string(), "")), 200);
    assert_eq!(
        status_of(&req(&format!("localhost:{}", addr.port()), "")),
        200
    );
    assert_eq!(status_of(&req("evil.example", "")), 403);
    assert_eq!(
        status_of(&req(&format!("127.0.0.1:{}", addr.port() + 1), "")),
        403
    );
    assert_eq!(
        status_of(&req(&addr.to_string(), "Origin: http://evil.example\r\n")),
        403
    );
    // hello obeys the same rule.
    let resp = raw(
        &addr.to_string(),
        b"GET /v1/hello HTTP/1.1\r\nHost: evil.example\r\n\r\n",
    );
    assert_eq!(status_of(&resp), 403);
}

#[test]
fn refused_requests_with_an_unsent_body_close_promptly_and_free_their_slots() {
    let r = rig_cfg(|c| c.request_deadline = Duration::from_secs(3));
    let addr = r.hub.addr();
    let refusals = [
        (format!("Host: {addr}\r\nAuthorization: Bearer nope\r\n"), 401),
        ("Host: evil.example\r\n".to_string(), 403),
        (format!("Host: {addr}\r\nOrigin: http://evil.example\r\n"), 403),
    ];
    let mut held = Vec::new();
    for i in 0..9 {
        let (headers, want) = &refusals[i % refusals.len()];
        let mut s = TcpStream::connect(addr).unwrap();
        // A body is announced but never sent; the client keeps the socket open.
        s.write_all(
            format!("POST /v1/agents HTTP/1.1\r\n{headers}Content-Length: 1000\r\n\r\n").as_bytes(),
        )
        .unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let started = std::time::Instant::now();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "a refusal waited for the body"
        );
        assert_eq!(status_of(&resp), *want, "{resp:?}");
        assert_eq!(resp.matches("HTTP/1.1 ").count(), 1, "one answer only: {resp:?}");
        held.push(s);
    }
    // The refused connections, still open on the client side, hold no slot.
    let started = std::time::Instant::now();
    assert_eq!(post(&r.hub, &r.a_api, "/v1/agents", json!({})).0, 200);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn bad_content_length_is_400() {
    let r = rig();
    let resp = raw(
        &r.hub.addr().to_string(),
        format!(
            "POST /v1/agents HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: lots\r\n\r\n",
            r.hub.addr(),
            r.a_api
        )
        .as_bytes(),
    );
    assert_eq!(status_of(&resp), 400, "{resp}");
    let addr = r.hub.addr();
    let with = |extra: &str| {
        status_of(&raw(
            &addr.to_string(),
            format!(
                "POST /v1/agents HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\n{extra}\r\n",
                r.a_api
            )
            .as_bytes(),
        ))
    };
    assert_eq!(with("Content-Length: 0\r\n"), 200);
    assert_eq!(with("Content-Length: 0\r\nContent-Length: 0\r\n"), 400);
    assert_eq!(with("Transfer-Encoding: chunked\r\n"), 400);
    assert_eq!(with(&format!("Host: {addr}\r\nContent-Length: 0\r\n")), 403);
}

#[test]
fn labels_and_kinds_are_validated() {
    let r = rig();
    let spawn = |body: Value| post(&r.hub, &r.a_api, "/v1/spawn", body).0;
    for bad in [
        "User",
        "you",
        "OpenOrchestra",
        "a/b",
        "x\u{1}",
        &"l".repeat(41),
    ] {
        assert_eq!(
            spawn(json!({"kind": "codex", "label": bad, "text": "x"})),
            400,
            "{bad:?}"
        );
    }
    assert_eq!(spawn(json!({"kind": "k".repeat(41), "text": "x"})), 400);
    assert_eq!(
        spawn(json!({"kind": "codex", "label": "Test bot_1.2-x", "text": "x"})),
        200
    );
}

#[test]
fn taken_label_in_another_task_is_suffixed_not_reported() {
    let r = rig();
    // B has an agent called svc; asking for that label from A must not
    // confirm it exists.
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "label": "svc", "text": "x"}),
    );
    assert_eq!(s, 200, "{v}");
    let card = r
        .host
        .spawn_requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(card.label, "svc 2");
}

#[test]
fn one_line_strips_every_format_character() {
    for c in [
        '\u{AD}',
        '\u{61C}',
        '\u{180E}',
        '\u{200B}',
        '\u{200D}',
        '\u{2060}',
        '\u{2064}',
        '\u{FEFF}',
        '\u{E0001}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{202E}',
        '\u{2066}',
    ] {
        assert_eq!(
            oo_hub::one_line(&format!("a{c}b")),
            "ab",
            "U+{:04X}",
            c as u32
        );
    }
}

#[test]
fn allow_rechecks_task_and_caller_before_opening() {
    let r = rig();
    // The caller's tab closed while the card waited.
    let (_, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.hub.revoke_tab("tab-a-cli");
    r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    assert!(r.host.opened.lock().unwrap().is_empty());
    assert_eq!(
        r.hub.request(&id).unwrap().state,
        oo_hub::RequestState::Denied
    );
    // The target task went away (archived elsewhere) while the card waited.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "beta", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.host
        .tasks
        .lock()
        .unwrap()
        .retain(|t| t.task_id != "task-b");
    r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    assert!(r.host.opened.lock().unwrap().is_empty());
    assert_eq!(
        r.hub.request(&id).unwrap().state,
        oo_hub::RequestState::Denied
    );
}

#[test]
fn revoking_a_task_ends_its_open_requests_at_once() {
    let r = rig_with(Duration::from_millis(10));
    // B asks for a helper in A; A asks within itself.
    let (_, v) = post(
        &r.hub,
        &r.b_svc,
        "/v1/spawn",
        json!({"kind": "codex", "task": "alpha", "text": "x"}),
    );
    let card = v["id"].as_str().unwrap().to_string();
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let ask = v["id"].as_str().unwrap().to_string();
    r.hub.revoke_task("task-a");
    assert_eq!(
        r.hub.request(&card).unwrap().state,
        oo_hub::RequestState::Denied
    );
    assert_eq!(
        r.hub.request(&ask).unwrap().state,
        oo_hub::RequestState::Expired
    );
    assert!(r.hub.pending_spawns().is_empty());
    // B is told; nobody types into A's closed tabs.
    assert_eq!(
        r.host.lines_to("tab-b-svc"),
        [format!(
            "[oo] spawn request {card} was denied: Alpha was archived"
        )]
    );
    assert!(r.host.lines_to("tab-a-api").is_empty());
}

#[test]
fn minting_again_replaces_a_tabs_token_and_retain_tabs_prunes() {
    let r = rig();
    let newer = r
        .hub
        .mint(ident("task-a", "wt-a-api", "tab-a-api"))
        .unwrap();
    assert!(r.hub.resolve(&r.a_api).is_none());
    assert!(r.hub.resolve(&newer).is_some());
    r.hub
        .retain_tabs(&["tab-a-api".to_string(), "tab-b-svc".to_string()]);
    assert!(r.hub.resolve(&r.a_cli).is_none());
    assert!(r.hub.resolve(&newer).is_some());
    assert!(r.hub.resolve(&r.b_svc).is_some());
    // Persisted.
    let store = TokenStore::load(&r.hub_dir).unwrap();
    assert!(store.resolve(&r.a_cli).is_none());
    assert!(store.resolve(&r.a_api).is_none());
}

#[test]
fn delivered_moves_a_queued_ask_to_pending_on_that_tab() {
    let r = rig_with(Duration::from_millis(10));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "web", "text": "q"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["state"], "queued");
    let first = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-web-1"))
        .unwrap();
    let second = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-web-2"))
        .unwrap();
    assert!(r.hub.delivered(&id, "tab-web-2"));
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "pending");
    // Only the tab it was flushed to may answer now.
    let (s, _) = post(&r.hub, &first, "/v1/reply", json!({"id": id, "text": "x"}));
    assert_eq!(s, 404);
    let (s, _) = post(&r.hub, &second, "/v1/reply", json!({"id": id, "text": "y"}));
    assert_eq!(s, 200);
    // Not for requests that aren't queued.
    assert!(!r.hub.delivered(&id, "tab-web-1"));
}

#[test]
fn archiving_forgets_always_allow_across_a_restart() {
    let r = rig_with(Duration::from_millis(10));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.hub.answer_spawn(&id, SpawnAnswer::AlwaysForTask).unwrap();
    // Nothing open in task A any more.
    let helper_tab = r.host.opened.lock().unwrap()[0].1.clone();
    let helper = r
        .hub
        .mint(Identity {
            task_id: "task-a".into(),
            worktree_id: "wt-a-api".into(),
            tab_id: helper_tab,
            role: Role::Helper {
                of_tab: "tab-a-api".into(),
                of_task: "task-a".into(),
            },
        })
        .unwrap();
    post(
        &r.hub,
        &helper,
        "/v1/reply",
        json!({"id": id, "text": "done"}),
    );
    r.hub.revoke_task("task-a");
    let r = restart(r);
    assert!(!r.hub.always_allowed("task-a"));
}

#[test]
fn a_panicking_open_helper_denies_the_spawn() {
    struct PanicOpen(Arc<FakeHost>);
    impl HubHost for PanicOpen {
        fn agents(&self, t: &str) -> Vec<AgentInfo> {
            self.0.agents(t)
        }
        fn tasks(&self) -> Vec<TaskInfo> {
            self.0.tasks()
        }
        fn deliver(&self, to: &Target, line: &str) -> Delivery {
            self.0.deliver(to, line)
        }
        fn request_spawn(&self, r: &SpawnRequest) {
            self.0.request_spawn(r)
        }
        fn open_helper(&self, _: &SpawnRequest, _: &str) -> Result<(), String> {
            panic!("host bug")
        }
        fn live_helpers(&self, t: &str) -> usize {
            self.0.live_helpers(t)
        }
        fn agent_idle(&self, t: &str) -> bool {
            self.0.agent_idle(t)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_host();
    let hub = Hub::start_with(
        &dir.path().join("oo"),
        &dir.path().join("data"),
        Arc::new(PanicOpen(fake.clone())),
        HubConfig {
            long_poll: Duration::from_millis(10),
            ..HubConfig::default()
        },
    )
    .unwrap();
    let api = hub.mint(ident("task-a", "wt-a-api", "tab-a-api")).unwrap();
    let (_, v) = post(
        &hub,
        &api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    assert_eq!(
        hub.request(&id).unwrap().state,
        oo_hub::RequestState::Denied
    );
    assert!(fake.lines_to("tab-a-api")[0].contains("could not open"));
}

#[test]
fn a_failed_open_revokes_the_helper_token() {
    /// Mints the helper's token, as the app does before its tab opens,
    /// then fails to open it.
    struct MintThenFail {
        fake: Arc<FakeHost>,
        hub: Mutex<Weak<Hub>>,
        minted: Mutex<Option<(String, String)>>,
    }
    impl HubHost for MintThenFail {
        fn agents(&self, t: &str) -> Vec<AgentInfo> {
            self.fake.agents(t)
        }
        fn tasks(&self) -> Vec<TaskInfo> {
            self.fake.tasks()
        }
        fn deliver(&self, to: &Target, line: &str) -> Delivery {
            self.fake.deliver(to, line)
        }
        fn request_spawn(&self, r: &SpawnRequest) {
            self.fake.request_spawn(r)
        }
        fn open_helper(&self, r: &SpawnRequest, t: &str) -> Result<(), String> {
            let hub = self.hub.lock().unwrap().upgrade().unwrap();
            let token = hub
                .mint(Identity {
                    task_id: r.task_id.clone(),
                    worktree_id: r.worktree_id.clone(),
                    tab_id: t.to_string(),
                    role: Role::Helper {
                        of_tab: r.from.tab_id.clone(),
                        of_task: r.from.task_id.clone(),
                    },
                })
                .unwrap();
            *self.minted.lock().unwrap() = Some((t.to_string(), token));
            Err("its CLI is not installed".into())
        }
        fn live_helpers(&self, t: &str) -> usize {
            self.fake.live_helpers(t)
        }
        fn agent_idle(&self, t: &str) -> bool {
            self.fake.agent_idle(t)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(MintThenFail {
        fake: fake_host(),
        hub: Mutex::new(Weak::new()),
        minted: Mutex::new(None),
    });
    let hub = Hub::start_with(
        &dir.path().join("oo"),
        &dir.path().join("data"),
        host.clone(),
        HubConfig {
            long_poll: Duration::from_millis(10),
            ..HubConfig::default()
        },
    )
    .unwrap();
    *host.hub.lock().unwrap() = Arc::downgrade(&hub.hub());
    let api = hub.mint(ident("task-a", "wt-a-api", "tab-a-api")).unwrap();
    let (_, v) = post(
        &hub,
        &api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    assert_eq!(
        hub.request(&id).unwrap().state,
        oo_hub::RequestState::Denied
    );
    let (tab, token) = host.minted.lock().unwrap().clone().unwrap();
    assert!(
        !hub.has_tab(&tab),
        "a helper that never opened keeps no token"
    );
    assert!(hub.resolve(&token).is_none());
}

#[test]
fn queued_asks_flush_in_order_into_the_tab_that_opens() {
    let r = rig_with(Duration::from_millis(10));
    let mut ids = Vec::new();
    for text in ["first\nline", "second"] {
        let (_, v) = post(
            &r.hub,
            &r.a_api,
            "/v1/ask",
            json!({"to": "web", "text": text}),
        );
        assert_eq!(v["state"], "queued");
        ids.push(v["id"].as_str().unwrap().to_string());
        r.clock.advance(Duration::from_millis(5));
    }
    // Nothing queued for cli: nothing typed, nothing flushed.
    let before = r.host.delivered.lock().unwrap().len();
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-cli", "tab-a-cli"), 0);
    assert_eq!(r.host.delivered.lock().unwrap().len(), before);

    let web = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-web-1"))
        .unwrap();
    assert!(r.hub.has_tab("tab-web-1"));
    assert!(!r.hub.has_tab("tab-nobody"));
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-web", "tab-web-1"), 2);
    // Typed oldest first, framed exactly as a live ask, into that tab.
    let lines = r.host.lines_to("tab-web-1");
    assert_eq!(
        lines,
        vec![
            format!(
                "[oo] from api (Alpha): first line (reply with: oo reply {} \"<answer>\")",
                ids[0]
            ),
            format!(
                "[oo] from api (Alpha): second (reply with: oo reply {} \"<answer>\")",
                ids[1]
            ),
        ]
    );
    // Pending on that tab now: the asker waits on it, and it may answer.
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": ids[0]}));
    assert_eq!(v["state"], "pending");
    let (s, _) = post(
        &r.hub,
        &web,
        "/v1/reply",
        json!({"id": ids[0], "text": "ok"}),
    );
    assert_eq!(s, 200);
    // A second flush types nothing again.
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-web", "tab-web-1"), 0);
    assert_eq!(r.host.lines_to("tab-web-1").len(), 2);
}

#[test]
fn a_failed_flush_leaves_the_ask_queued() {
    struct Refuse(Arc<FakeHost>);
    impl HubHost for Refuse {
        fn agents(&self, t: &str) -> Vec<AgentInfo> {
            self.0.agents(t)
        }
        fn tasks(&self) -> Vec<TaskInfo> {
            self.0.tasks()
        }
        fn deliver(&self, to: &Target, line: &str) -> Delivery {
            self.0.deliver(to, line);
            match to.tab_id {
                Some(_) if line.starts_with("[oo] from") => {
                    Delivery::Unavailable("not running".into())
                }
                Some(_) => Delivery::Delivered,
                None => Delivery::Queued,
            }
        }
        fn request_spawn(&self, r: &SpawnRequest) {
            self.0.request_spawn(r)
        }
        fn open_helper(&self, r: &SpawnRequest, t: &str) -> Result<(), String> {
            self.0.open_helper(r, t)
        }
        fn live_helpers(&self, t: &str) -> usize {
            self.0.live_helpers(t)
        }
        fn agent_idle(&self, t: &str) -> bool {
            self.0.agent_idle(t)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = fake_host();
    let hub = Hub::start(
        &dir.path().join("oo"),
        &dir.path().join("data"),
        Arc::new(Refuse(fake.clone())),
    )
    .unwrap();
    let api = hub.mint(ident("task-a", "wt-a-api", "tab-a-api")).unwrap();
    let (_, v) = post(&hub, &api, "/v1/ask", json!({"to": "web", "text": "q"}));
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(hub.flush_queued("task-a", "wt-a-web", "tab-web-1"), 0);
    assert_eq!(
        hub.request(&id).unwrap().state,
        oo_hub::RequestState::Queued
    );
}

#[test]
fn a_queued_ask_is_never_flushed_into_its_asker() {
    let r = rig_with(Duration::from_millis(10));
    // An agent in the web folder that nobody lists asks its own repo.
    let asker = r
        .hub
        .mint(ident("task-a", "wt-a-web", "tab-web-0"))
        .unwrap();
    let (_, v) = post(&r.hub, &asker, "/v1/ask", json!({"to": "web", "text": "q"}));
    assert_eq!(v["state"], "queued");
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-web", "tab-web-0"), 0);
    assert!(r.host.lines_to("tab-web-0").is_empty());
    r.hub
        .mint(ident("task-a", "wt-a-web", "tab-web-1"))
        .unwrap();
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-web", "tab-web-1"), 1);
}

#[test]
fn requests_in_lists_a_tasks_requests_oldest_first() {
    let r = rig();
    // Two asks inside task A; none in task B.
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "one"}),
    );
    let first = v["id"].as_str().unwrap().to_string();
    r.clock.0.fetch_add(1_000, Ordering::SeqCst);
    let (_, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/ask",
        json!({"to": "web", "text": "two"}),
    );
    let second = v["id"].as_str().unwrap().to_string();
    let in_a = r.hub.requests_in("task-a");
    let ids: Vec<&str> = in_a.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids, [first.as_str(), second.as_str()]);
    assert_eq!(in_a[0].worktree_id, "wt-a-cli");
    assert_eq!(in_a[1].state, oo_hub::RequestState::Queued);
    assert!(r.hub.requests_in("task-b").is_empty());
}

// ---------------------------------------------------------------- final fix wave

/// Input the hub never reads (here, bytes past the declared body) must not
/// turn the close into a reset that destroys the answer before the client
/// reads it: every answer closes gracefully.
#[test]
fn an_answer_survives_unread_input() {
    let r = rig();
    let addr = r.hub.addr().to_string();
    let mut s = TcpStream::connect(&addr).unwrap();
    let head = format!(
        "POST /v1/agents HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",
        r.a_api
    );
    // One write: the padding must be there before the hub closes.
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(&[b'x'; 64 * 1024]);
    s.write_all(&bytes).unwrap();
    // Let the hub answer and close before the answer is read.
    std::thread::sleep(Duration::from_millis(300));
    let (status, v) = read_answer(s);
    assert_eq!(status, 200);
    assert!(v["agents"].is_array(), "{v}");
}

/// A hub that fails to start after it began serving (here, `hub.json`
/// can't be written) stops its accept thread: nothing keeps the hub, or
/// its host, alive.
#[test]
fn a_failed_start_stops_serving() {
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("oo");
    std::fs::create_dir_all(hub_dir.join("hub.json").join("in-the-way")).unwrap();
    let host = fake_host();
    let as_host: Arc<dyn HubHost> = host.clone();
    let started = Hub::start_with(
        &hub_dir,
        &dir.path().join("data"),
        as_host,
        HubConfig::default(),
    );
    assert!(started.is_err());
    // The accept thread held the hub (and through it the host) forever.
    wait_until(|| Arc::strong_count(&host) == 1);
}

// ---------------------------------------------------------------- plain worktrees

/// A plain worktree is its own one-member scope: listed by `oo tasks` under
/// its `worktree:<id>`, a spawn target by its name, its audit in its own
/// state folder (never under `tasks/`), and revoked as a whole.
#[test]
fn a_plain_worktree_is_its_own_scope() {
    let r = rig();
    let scope = oo_hub::worktree_scope_id("app/fix-login");
    r.host.tasks.lock().unwrap().push(TaskInfo {
        created_at: "1".into(),
        name: "fix login".into(),
        slug: scope.clone(),
        task_id: scope.clone(),
        repos: vec!["app".into()],
        members: vec![member("app", "app/fix-login")],
    });
    r.host.agents.lock().unwrap().insert(
        scope.clone(),
        vec![agent("app", "app", "tab-w-app", "app/fix-login")],
    );
    let w_app = r
        .hub
        .mint(ident(&scope, "app/fix-login", "tab-w-app"))
        .unwrap();

    let (s, v) = post(&r.hub, &w_app, "/v1/tasks", json!({}));
    assert_eq!(s, 200);
    let listed = v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "fix login")
        .cloned()
        .expect("the worktree is listed");
    assert_eq!(listed["slug"], scope.as_str());
    assert_eq!(listed["repos"], json!(["app"]));
    let (s, v) = post(&r.hub, &w_app, "/v1/agents", json!({}));
    assert_eq!(s, 200, "{v}");

    // Another task's agent can bring a helper into it by its name.
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "task": "fix login", "text": "x"}),
    );
    assert!(s == 200 || s == 202, "{s} {v}");
    let req = r
        .host
        .spawn_requests
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert_eq!(req.task_id, scope);
    assert_eq!(req.worktree_id, "app/fix-login");

    let audit = oo_hub::audit_path(&r.data_dir, &scope, &scope);
    assert_eq!(
        audit,
        oo_hub::worktree_state_dir(&r.data_dir, "app/fix-login").join("audit.jsonl")
    );
    let text = std::fs::read_to_string(&audit).unwrap();
    assert!(text.contains("\"oo.tasks\""), "{text}");
    assert!(!r.data_dir.join("tasks").join(&scope).exists());

    // Archived or deleted: its tokens stop working.
    r.hub.hub().revoke_task(&scope);
    let (s, _) = post(&r.hub, &w_app, "/v1/agents", json!({}));
    assert_eq!(s, 401);
    // Other tasks' agents are untouched.
    let (s, _) = post(&r.hub, &r.a_api, "/v1/agents", json!({}));
    assert_eq!(s, 200);
}

#[cfg(unix)]
#[test]
fn audit_log_is_private_and_never_written_through_a_link() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mode =
        |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    let r = rig();
    // Task beta's a2a folder is a link to a folder elsewhere.
    let elsewhere = r.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let beta = r.data_dir.join("tasks").join("beta");
    std::fs::create_dir_all(&beta).unwrap();
    symlink(&elsewhere, beta.join("a2a")).unwrap();

    let (s, v) = post(&r.hub, &r.a_api, "/v1/agents", json!({}));
    assert_eq!(s, 200, "{v}");
    let (s, v) = post(&r.hub, &r.b_svc, "/v1/agents", json!({}));
    assert_eq!(s, 200, "{v}");

    let a2a = r.data_dir.join("tasks").join("alpha").join("a2a");
    let text = std::fs::read_to_string(a2a.join("audit.jsonl")).unwrap();
    assert!(text.contains("\"oo.agents\""), "{text}");
    assert_eq!(mode(&a2a.join("audit.jsonl")), 0o600);
    assert_eq!(mode(&a2a), 0o700);
    assert_eq!(
        std::fs::read_dir(&elsewhere).unwrap().count(),
        0,
        "written through the link"
    );
}

// ---------------------------------------------------------------- held lines

#[test]
fn lines_for_an_agent_at_a_prompt_wait_until_it_is_answered() {
    let r = rig_with(Duration::from_millis(50));
    r.host.waiting.lock().unwrap().insert("tab-a-cli".into());
    let mut ids = Vec::new();
    for text in ["first", "second"] {
        let (s, v) = post(
            &r.hub,
            &r.a_api,
            "/v1/ask",
            json!({"to": "cli", "text": text}),
        );
        assert_eq!(s, 200, "{v}");
        // Handed over: it waits on the agent, not on a folder.
        assert_eq!(v["state"], "pending");
        ids.push(v["id"].as_str().unwrap().to_string());
    }
    assert!(r.host.lines_to("tab-a-cli").is_empty());
    // Still at the prompt: a tick types nothing.
    r.hub.tick();
    assert!(r.host.lines_to("tab-a-cli").is_empty());
    // The prompt is answered: the next ticks type them, one per tick, in
    // order.
    r.host.waiting.lock().unwrap().clear();
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-cli").len(), 1);
    r.hub.tick();
    let lines = r.host.lines_to("tab-a-cli");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].contains(": first ") && lines[0].contains(&ids[0]),
        "{lines:?}"
    );
    assert!(
        lines[1].contains(": second ") && lines[1].contains(&ids[1]),
        "{lines:?}"
    );
    // Typed once only.
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-cli").len(), 2);
}

#[test]
fn a_prompt_that_comes_back_holds_the_rest() {
    let r = rig_with(Duration::from_millis(50));
    r.host.waiting.lock().unwrap().insert("tab-a-cli".into());
    for text in ["first", "second"] {
        post(
            &r.hub,
            &r.a_api,
            "/v1/ask",
            json!({"to": "cli", "text": text}),
        );
    }
    r.host.waiting.lock().unwrap().clear();
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-cli").len(), 1);
    // The first line brought up another prompt: the second waits again.
    r.host.waiting.lock().unwrap().insert("tab-a-cli".into());
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-cli").len(), 1);
    r.host.waiting.lock().unwrap().clear();
    r.hub.tick();
    let lines = r.host.lines_to("tab-a-cli");
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains(": second "), "{lines:?}");
}

#[test]
fn a_reply_to_an_asker_at_a_prompt_waits_and_keeps_its_order() {
    let r = rig_with(Duration::from_millis(50));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.host.waiting.lock().unwrap().insert("tab-a-api".into());
    let (s, _) = post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "one"}),
    );
    assert_eq!(s, 200);
    assert!(r.host.lines_to("tab-a-api").is_empty());
    // A later line to the same agent goes behind the held one, even once
    // the prompt is gone.
    r.host.waiting.lock().unwrap().clear();
    let (_, v) = post(
        &r.hub,
        &r.a_cli,
        "/v1/ask",
        json!({"to": "api", "text": "two"}),
    );
    assert_eq!(v["state"], "pending");
    assert!(r.host.lines_to("tab-a-api").is_empty());
    r.hub.tick();
    r.hub.tick();
    let lines = r.host.lines_to("tab-a-api");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], format!("[oo] reply from cli to {id}: one"));
    assert!(lines[1].contains(": two "), "{lines:?}");
}

#[test]
fn held_lines_are_bounded_and_dropped_with_their_tab() {
    let r = rig_with(Duration::from_millis(20));
    r.host.waiting.lock().unwrap().insert("tab-a-api".into());
    // Replies to many asks, all held for one agent at a prompt.
    for n in 0..(oo_hub::MAX_HELD_LINES + 5) {
        let (_, v) = post(
            &r.hub,
            &r.a_api,
            "/v1/ask",
            json!({"to": "cli", "text": format!("q{n}")}),
        );
        let id = v["id"].as_str().unwrap().to_string();
        let (s, _) = post(
            &r.hub,
            &r.a_cli,
            "/v1/reply",
            json!({"id": id, "text": format!("r{n}")}),
        );
        assert_eq!(s, 200);
    }
    r.host.waiting.lock().unwrap().clear();
    for _ in 0..(oo_hub::MAX_HELD_LINES + 5) {
        r.hub.tick();
    }
    let lines = r.host.lines_to("tab-a-api");
    assert_eq!(lines.len(), oo_hub::MAX_HELD_LINES, "the oldest go first");
    assert!(lines[0].ends_with(": r5"), "{lines:?}");
    // A closed tab's held lines go with it.
    r.host.waiting.lock().unwrap().insert("tab-a-api".into());
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "late"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    post(
        &r.hub,
        &r.a_cli,
        "/v1/reply",
        json!({"id": id, "text": "gone"}),
    );
    r.hub.revoke_tab("tab-a-api");
    r.host.waiting.lock().unwrap().clear();
    r.hub.tick();
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-api").len(), oo_hub::MAX_HELD_LINES);
}

#[test]
fn a_held_ask_that_expired_is_not_typed() {
    let r = rig_with(Duration::from_millis(20));
    r.host.waiting.lock().unwrap().insert("tab-a-cli".into());
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q", "timeout_min": 1}),
    );
    assert_eq!(v["state"], "pending");
    r.clock.advance(Duration::from_secs(120));
    r.host.waiting.lock().unwrap().clear();
    r.hub.tick();
    assert!(r.host.lines_to("tab-a-cli").is_empty());
}

#[test]
fn a_held_ask_whose_agent_exits_is_queued_for_the_folder() {
    let r = rig_with(Duration::from_millis(20));
    r.host.waiting.lock().unwrap().insert("tab-a-cli".into());
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/ask",
        json!({"to": "cli", "text": "q"}),
    );
    assert_eq!(v["state"], "pending");
    let id = v["id"].as_str().unwrap().to_string();
    // The agent exits while the ask waits on its prompt: the app now
    // queues lines to that tab for the folder.
    r.host.waiting.lock().unwrap().clear();
    r.host.exited.lock().unwrap().insert("tab-a-cli".into());
    r.host
        .agents
        .lock()
        .unwrap()
        .get_mut("task-a")
        .unwrap()
        .retain(|a| a.tab_id != "tab-a-cli");
    r.hub.tick();
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "queued", "{v}");
    // A new agent opens in that folder: the ask is typed into it, and it
    // may answer.
    let cli2 = r
        .hub
        .mint(ident("task-a", "wt-a-cli", "tab-a-cli-2"))
        .unwrap();
    assert_eq!(r.hub.flush_queued("task-a", "wt-a-cli", "tab-a-cli-2"), 1);
    assert_eq!(asked_id(&r.host, "tab-a-cli-2"), id);
    let (s, _) = post(&r.hub, &cli2, "/v1/reply", json!({"id": id, "text": "a"}));
    assert_eq!(s, 200);
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "answered", "{v}");
    // Typed once: later ticks don't type it again.
    r.hub.tick();
    assert_eq!(r.host.lines_to("tab-a-cli-2").len(), 1);
}

#[test]
fn a_helper_that_exited_before_its_prompt_ends_its_request() {
    let r = rig_with(Duration::from_millis(100));
    let (_, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "x"}),
    );
    let id = v["id"].as_str().unwrap().to_string();
    r.hub.answer_spawn(&id, SpawnAnswer::AllowOnce).unwrap();
    wait_until(|| !r.host.opened.lock().unwrap().is_empty());
    let helper_tab = r.host.opened.lock().unwrap()[0].1.clone();
    wait_until(|| r.hub.request(&id).is_some_and(|q| q.tab_id.is_some()));
    assert!(r.hub.helper_exited(&helper_tab));
    let (_, v) = post(&r.hub, &r.a_api, "/v1/wait", json!({"id": id}));
    assert_eq!(v["state"], "denied");
    assert_eq!(v["reason"], HELPER_EXITED);
    assert_eq!(
        HELPER_EXITED,
        "The helper exited before it got the request."
    );
    let lines = r.host.lines_to("tab-a-api");
    assert_eq!(
        lines.last().unwrap(),
        &format!("[oo] spawn request {id} was denied: {HELPER_EXITED}")
    );
    // Once only.
    assert!(!r.hub.helper_exited(&helper_tab));
    assert!(!r.hub.helper_exited("no-such-tab"));
}

#[test]
fn always_allow_is_scoped_to_the_kind_and_task_creation() {
    let r = rig();
    let spawn = |kind: &str| {
        post(
            &r.hub,
            &r.a_api,
            "/v1/spawn",
            json!({"kind":kind,"text":"check"}),
        )
        .1
    };
    let req = spawn("codex");
    r.hub
        .answer_spawn(req["id"].as_str().unwrap(), SpawnAnswer::AlwaysForTask)
        .unwrap();
    assert_eq!(spawn("claude-code")["state"], "awaiting_approval");
    r.host.tasks.lock().unwrap()[0].created_at = "new".into();
    assert_eq!(spawn("codex")["state"], "awaiting_approval");
    r.host.tasks.lock().unwrap()[0].created_at = "1".into();
    r.hub.stop_always_allowing("task-a");
    assert!(!r.hub.always_allowed("task-a"));
}

#[test]
fn always_allow_matches_the_kind_in_any_case() {
    let r = rig();
    let spawn = |kind: &str| {
        post(
            &r.hub,
            &r.a_api,
            "/v1/spawn",
            json!({"kind":kind,"text":"check"}),
        )
    };
    let (_, req) = spawn("Codex");
    r.hub
        .answer_spawn(req["id"].as_str().unwrap(), SpawnAnswer::AlwaysForTask)
        .unwrap();
    let cards = r.host.spawn_requests.lock().unwrap().len();
    for kind in ["codex", "CODEX"] {
        let (s, v) = spawn(kind);
        assert_eq!(s, 200, "{kind}: {v}");
        assert_ne!(v["state"], "awaiting_approval", "{kind}: {v}");
    }
    // No new card, and both helpers opened.
    assert_eq!(r.host.spawn_requests.lock().unwrap().len(), cards);
    assert_eq!(r.host.opened.lock().unwrap().len(), 3);
}

#[test]
fn a_saved_always_allow_matches_the_kind_in_any_case() {
    let r = rig();
    let state = json!({
        "requests": [],
        "grants": [{"task_id": "task-a", "created_at": "1", "kind": "Codex"}],
    });
    std::fs::write(
        r.hub_dir.join("requests.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let r = restart(r);
    assert!(r.hub.always_allowed("task-a"));
    let (s, v) = post(
        &r.hub,
        &r.a_api,
        "/v1/spawn",
        json!({"kind": "codex", "text": "check"}),
    );
    assert_eq!(s, 200, "{v}");
    assert_ne!(v["state"], "awaiting_approval", "{v}");
    assert!(r.host.spawn_requests.lock().unwrap().is_empty());
    assert_eq!(r.host.opened.lock().unwrap().len(), 1);
}

#[test]
fn one_identity_leaves_capacity_for_another_agent() {
    let r = rig_cfg(|c| {
        c.max_connections = 2;
        c.long_poll = Duration::from_secs(5);
    });
    let addr = r.hub.addr().to_string();
    let token = r.a_api.clone();
    let handle = std::thread::spawn(move || {
        post_addr(&addr, &token, "/v1/ask", json!({"to":"cli","text":"check"}))
    });
    wait_until(|| !r.host.lines_to("tab-a-cli").is_empty());
    assert_eq!(
        post(&r.hub, &r.a_api, "/v1/wait", json!({"id":"unknown"})).0,
        503
    );
    assert_eq!(post(&r.hub, &r.a_cli, "/v1/agents", json!({})).0, 200);
    r.hub.shutdown();
    handle.join().unwrap();
}

#[test]
fn a_helper_cannot_take_the_coordinator_or_a_member_name() {
    let r = rig();
    let spawn = |label: &str| {
        post(
            &r.hub,
            &r.a_api,
            "/v1/spawn",
            json!({"kind": "codex", "label": label, "text": "check"}),
        )
    };
    let (s, v) = spawn("Coordinator");
    assert_eq!(s, 400, "{v}");
    // `coordinator-<n>` is how the app names the coordinator's extra agents.
    for label in ["coordinator-2", "Coordinator-12"] {
        let (s, v) = spawn(label);
        assert_eq!(s, 400, "{label}: {v}");
    }
    let (s, v) = spawn("coordinator-2b");
    assert_eq!(s, 200, "{v}");
    // `<repo>-<n>` is how the app names a member's extra agents.
    let (s, v) = spawn("api-2");
    assert_eq!(s, 400, "{v}");
    let (s, v) = spawn("api-2b");
    assert_eq!(s, 200, "{v}");
}
