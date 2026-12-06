//! A2–A4 tests — the peer adapters (architecture §4.5).
//!
//! The OpenCode tests stand up a real TCP server speaking real HTTP/1.1 + SSE,
//! so the hand-rolled client in `sse.rs` is exercised against actual bytes
//! rather than a mock of itself.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Both codex tests point HARNESS_CODEX_HOME at their own tempdir; the
/// variable is process-global, so they must not run concurrently.
static CODEX_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use agent_runtime::sse::SseStream;
use agent_runtime::{
    AgentCommand, AgentKind, AgentRuntime, AgentSignal, AgentState, AntigravityRuntime,
    ClaudeCodeRuntime, CodexRuntime, ConfigurableRuntime, GrokRuntime, HookInstall, KimiRuntime,
    MuseRuntime, OpenCodeRuntime, SignalKind, SignalProfile, WaitFidelity, WaitReason,
};

const RECV: Duration = Duration::from_secs(10);

// ---- SSE client ------------------------------------------------------------

/// Serve one canned SSE response, optionally chunked, then close.
fn serve_once(body: &'static str, chunked: bool) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        // Drain the request headers.
        {
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
        }
        if chunked {
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                  Transfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
            // Deliberately split mid-frame so the un-chunker has to reassemble.
            let (a, b) = body.split_at(body.len() / 2);
            for part in [a, b] {
                write!(sock, "{:x}\r\n", part.len()).unwrap();
                sock.write_all(part.as_bytes()).unwrap();
                sock.write_all(b"\r\n").unwrap();
            }
            sock.write_all(b"0\r\n\r\n").unwrap();
        } else {
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .unwrap();
            sock.write_all(body.as_bytes()).unwrap();
        }
        sock.flush().unwrap();
    });
    port
}

const EVENTS: &str = "event: session.updated\ndata: {\"type\":\"session.updated\"}\n\n\
event: permission.updated\ndata: {\"type\":\"permission.updated\",\"id\":\"p1\"}\n\n\
event: session.idle\ndata: {\"type\":\"session.idle\"}\n\n";

#[test]
fn sse_client_reads_plain_event_stream() {
    let port = serve_once(EVENTS, false);
    let events: Vec<_> = SseStream::connect("127.0.0.1", port, "/event")
        .unwrap()
        .collect();
    assert_eq!(events.len(), 3, "{events:#?}");
    assert_eq!(events[0].event.as_deref(), Some("session.updated"));
    assert_eq!(events[1].event.as_deref(), Some("permission.updated"));
    assert!(events[1].data.contains("\"id\":\"p1\""));
    assert_eq!(events[2].event.as_deref(), Some("session.idle"));
}

#[test]
fn sse_client_handles_chunked_transfer_encoding() {
    // A streaming endpoint normally responds chunked, and the chunk boundaries
    // do not respect event boundaries — the client must reassemble.
    let port = serve_once(EVENTS, true);
    let events: Vec<_> = SseStream::connect("127.0.0.1", port, "/event")
        .unwrap()
        .collect();
    assert_eq!(events.len(), 3, "{events:#?}");
    assert_eq!(events[1].event.as_deref(), Some("permission.updated"));
}

#[test]
fn sse_client_joins_multiline_data_and_skips_comments() {
    let port = serve_once(
        ": keep-alive\ndata: one\ndata: two\n\nid: 7\ndata: three\n\n",
        false,
    );
    let events: Vec<_> = SseStream::connect("127.0.0.1", port, "/event")
        .unwrap()
        .collect();
    assert_eq!(events.len(), 2, "{events:#?}");
    assert_eq!(events[0].data, "one\ntwo");
    assert_eq!(events[1].data, "three");
}

#[test]
fn sse_client_rejects_a_non_200_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    });
    assert!(SseStream::connect("127.0.0.1", port, "/event").is_err());
}

#[test]
fn sse_connect_fails_cleanly_when_nothing_is_listening() {
    // The agent's server is not up until the user starts it, so this is the
    // normal case, not an error path.
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }; // listener dropped -> port closed
    assert!(SseStream::connect("127.0.0.1", port, "/event").is_err());
}

// ---- OpenCode adapter ------------------------------------------------------

#[test]
fn opencode_event_classification_is_conservative() {
    use agent_runtime::sse::SseEvent;
    let classify = |name: &str, data: &str| {
        let _ = SseEvent::default();
        agent_runtime::opencode_classify(&Some(name.to_string()), data)
    };
    assert_eq!(
        classify("permission.updated", "{}"),
        Some((AgentState::Waiting, WaitReason::PermissionPrompt))
    );
    assert_eq!(
        classify("session.idle", "{}"),
        Some((AgentState::Idle, WaitReason::TurnComplete))
    );
    assert_eq!(
        classify("message.part.updated", "{}"),
        Some((AgentState::Running, WaitReason::None))
    );
    // An unrecognized event must NOT become a false Waiting — that is the one
    // failure mode R11 exists to prevent.
    assert_eq!(classify("some.future.event", "{}"), None);
    // The type may arrive in the payload rather than the SSE event field.
    assert_eq!(
        agent_runtime::opencode_classify(&None, "{\"type\":\"session.idle\"}"),
        Some((AgentState::Idle, WaitReason::TurnComplete))
    );
}

#[test]
fn opencode_streams_normalized_signals_from_a_live_server() {
    let port = serve_once(EVENTS, true);
    let wt = tempfile::tempdir().unwrap();
    // An explicit endpoint streams whatever the installed CLI: this is the
    // OpenCode 1.x fallback. OpenCode 2 reports through the status file.
    let rt = OpenCodeRuntime::with_endpoint(wt.path(), "127.0.0.1", port);

    assert_eq!(rt.kind(), AgentKind::OpenCode);
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    // permission.updated is a real blocked-on-you event, so this adapter may
    // raise an OS notification.
    assert_eq!(rt.fidelity(), WaitFidelity::Exact);

    let rx = rt.subscribe().expect("OpenCode produces its own stream");

    let running = rx.recv_timeout(RECV).unwrap();
    assert_eq!(running.state, AgentState::Running);
    assert_eq!(running.worktree_root, wt.path());
    assert_eq!(running.kind, AgentKind::OpenCode);

    let waiting = rx.recv_timeout(RECV).unwrap();
    assert_eq!(waiting.state, AgentState::Waiting);
    assert_eq!(waiting.reason, WaitReason::PermissionPrompt);
    assert!(
        waiting.should_notify(rt.fidelity()),
        "Exact + Waiting must notify"
    );

    let idle = rx.recv_timeout(RECV).unwrap();
    assert_eq!(idle.state, AgentState::Idle);
}

#[test]
fn opencode_writes_nothing_without_a_state_dir() {
    // Its plugins live in the state dir; nothing goes into the worktree.
    let wt = tempfile::tempdir().unwrap();
    let rt = OpenCodeRuntime::new(wt.path());
    assert!(rt.on_spawn(wt.path()).is_ok());
    assert_eq!(std::fs::read_dir(wt.path()).unwrap().count(), 0);
}

#[test]
fn concurrent_opencode_launches_install_complete_shims() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let ready = std::sync::Barrier::new(16);
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                let runtime = OpenCodeRuntime::new(path).with_state_dir(path);
                ready.wait();
                runtime.on_spawn(path).unwrap();
            });
        }
    });

    let shims = path.join("shims");
    let plugin = shims.join("opencode-remote");
    let package: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(plugin.join("package.json")).unwrap())
            .unwrap();
    assert_eq!(package["exports"]["./tui"], "./tui.js");
    assert_eq!(
        std::fs::read_to_string(plugin.join("tui.js")).unwrap(),
        include_str!("../shims/opencode-remote-tui.js"),
    );
    assert_eq!(
        std::fs::read_to_string(shims.join("opencode-remote-launch.mjs")).unwrap(),
        include_str!("../shims/opencode-remote-launch.mjs"),
    );
    let status = shims.join("opencode-status");
    let package: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(status.join("package.json")).unwrap())
            .unwrap();
    assert_eq!(package["exports"]["./tui"], "./tui.js");
    assert_eq!(
        std::fs::read_to_string(status.join("tui.js")).unwrap(),
        include_str!("../shims/opencode-status-tui.js"),
    );
    assert_eq!(
        std::fs::read_to_string(status.join("status.mjs")).unwrap(),
        include_str!("../shims/opencode-status.mjs"),
    );
    // The status plugin imports the hooks' shared helper from `..`.
    assert_eq!(
        std::fs::read_to_string(shims.join("remote-tab.mjs")).unwrap(),
        include_str!("../shims/remote-tab.mjs"),
    );
    assert_eq!(std::fs::read_dir(shims).unwrap().count(), 4);
    assert_eq!(std::fs::read_dir(plugin).unwrap().count(), 2);
    assert_eq!(std::fs::read_dir(status).unwrap().count(), 3);
}

#[test]
fn opencode_reports_through_the_status_file() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = agent_runtime::runtime_for(&AgentKind::OpenCode, wt.path(), state.path());
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    assert_eq!(rt.fidelity(), WaitFidelity::Exact);
    // The status plugin writes .harness/, which must stay out of git.
    assert!(rt.ignored_paths().contains(&".harness/"));
}

#[test]
fn opencode_launches_through_the_plugin_launcher() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = OpenCodeRuntime::new(wt.path()).with_state_dir(state.path());
    let command = agent_runtime::AgentCommand {
        program: "/usr/local/bin/opencode".into(),
        args: vec!["--continue".into()],
        env: vec![("HARNESS_AGENT_TAB_ID".into(), "7".into())],
        label: "opencode".into(),
    };
    // Not installed yet: the CLI runs as is.
    assert_eq!(rt.prepare_launch(command.clone()), command);

    rt.on_spawn(wt.path()).unwrap();
    let launched = rt.prepare_launch(command.clone());
    let Some(node) = launched.program.file_name() else {
        panic!("no program");
    };
    if node != "node" {
        eprintln!("node not installed — skipping launcher wiring check");
        return;
    }
    let launcher = state.path().join("shims/opencode-remote-launch.mjs");
    assert_eq!(
        launched.args,
        [
            launcher.to_str().unwrap(),
            "/usr/local/bin/opencode",
            "--continue"
        ]
    );
    assert_eq!(launched.env, command.env);
}

/// Run `opencode-remote-launch.mjs` from an installed state dir with `env`,
/// exec'ing node to print the env OpenCode would see. `None` without node.
fn opencode_launch_env(env: &[(&str, &str)]) -> Option<serde_json::Value> {
    opencode_launch_env_with(env, None)
}

/// [`opencode_launch_env`] with the user's `cli.json` set to `cli_json`.
fn opencode_launch_env_with(
    env: &[(&str, &str)],
    cli_json: Option<&str>,
) -> Option<serde_json::Value> {
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    if let Some(text) = cli_json {
        std::fs::create_dir_all(config.path().join("opencode")).unwrap();
        std::fs::write(config.path().join("opencode/cli.json"), text).unwrap();
    }
    OpenCodeRuntime::new(state.path())
        .with_state_dir(state.path())
        .on_spawn(state.path())
        .unwrap();
    let node = which_node()?;
    let mut cmd = std::process::Command::new(&node);
    cmd.arg(state.path().join("shims/opencode-remote-launch.mjs"))
        .arg(&node)
        .args([
            "-e",
            "process.stdout.write(JSON.stringify({config: process.env.OPENCODE_CLI_CONFIG_CONTENT ?? null, remote: process.env.HARNESS_OPENCODE_REMOTE_DIR ?? null}))",
        ])
        .env("XDG_CONFIG_HOME", config.path())
        .env_remove("OPENCODE_CLI_CONFIG_CONTENT")
        .env_remove("HARNESS_OPENCODE_REMOTE_DIR")
        .env_remove("HARNESS_AGENT_TAB_ID")
        .env_remove("HARNESS_AGENT_WORKTREE")
        .env_remove("HARNESS_REMOTE_SESSION");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "launcher failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Make paths comparable across temp dirs (macOS's /var is /private/var).
    let real = std::fs::canonicalize(state.path()).unwrap();
    let anonymize = |text: &str| {
        [real.as_path(), state.path()]
            .iter()
            .fold(text.to_string(), |text, dir| {
                text.replace(dir.to_str().unwrap(), "$STATE")
            })
    };
    if let Some(config) = value["config"].as_str() {
        value["config"] = serde_json::from_str(&anonymize(config)).unwrap();
    }
    if let Some(remote) = value["remote"].as_str() {
        value["remote"] = anonymize(remote).into();
    }
    Some(value)
}

fn which_node() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("node"))
            .find(|p| p.is_file())
    })
}

#[test]
fn opencode_launcher_injects_the_status_plugin_in_every_app_tab() {
    // A plain (non-tmux) tab: status only, no transcript sync.
    let Some(plain) = opencode_launch_env(&[("HARNESS_AGENT_TAB_ID", "7")]) else {
        eprintln!("node not installed — skipping launcher check");
        return;
    };
    assert_eq!(
        plain["config"],
        serde_json::json!({ "plugins": ["$STATE/shims/opencode-status"] })
    );
    assert!(plain["remote"].is_null());

    // A tmux-backed tab gets both, status first.
    let tmux = opencode_launch_env(&[
        ("HARNESS_AGENT_TAB_ID", "7"),
        ("HARNESS_REMOTE_SESSION", "harness_wt_7"),
    ])
    .unwrap();
    assert_eq!(
        tmux["config"],
        serde_json::json!({ "plugins": ["$STATE/shims/opencode-status", "$STATE/shims/opencode-remote"] })
    );
    assert_eq!(tmux["remote"], "$STATE/remote/opencode");

    // Outside the app nothing changes.
    let outside = opencode_launch_env(&[]).unwrap();
    assert!(outside["config"].is_null());
}

#[test]
fn opencode_launcher_keeps_plugins_from_a_jsonc_cli_config() {
    // OpenCode parses cli.json as JSONC. Comments and trailing commas must not
    // make the launcher drop the user's plugins, or skip ours.
    let cli_json = r#"{
  // the user's own plugins
  "plugins": [
    "/opt/odd,]//name", /* a comma-bracket and slashes inside a string */
    { "package": "/opt/with-options", "options": { "a": [1, 2,], }, },
  ],
}"#;
    let Some(env) = opencode_launch_env_with(&[("HARNESS_AGENT_TAB_ID", "7")], Some(cli_json))
    else {
        eprintln!("node not installed — skipping launcher check");
        return;
    };
    assert_eq!(
        env["config"],
        serde_json::json!({ "plugins": [
            "/opt/odd,]//name",
            { "package": "/opt/with-options", "options": { "a": [1, 2] } },
            "$STATE/shims/opencode-status",
        ] })
    );
}

/// Drive `opencode-status.mjs` with a fake TUI context. `script` runs with
/// `core` (the module), `writes` (states written, in order) and `fake`
/// (mutable store + router) in scope, and its result is printed as JSON.
/// `None` without node.
fn opencode_status_script(script: &str) -> Option<serde_json::Value> {
    let core = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/opencode-status.mjs");
    let prelude = format!(
        r#"
const core = await import({core:?});
const fake = {{
  route: {{ type: "home" }},
  status: {{}}, permission: {{}}, form: {{}}, parent: {{}},
  listeners: [],
  emit(name) {{ for (const cb of this.listeners) cb({{ name, details: {{}} }}); }},
}};
const root = (id) => (fake.parent[id] ? root(fake.parent[id]) : id);
const data = {{
  listen(cb) {{ fake.listeners.push(cb); return () => {{ fake.listeners = fake.listeners.filter((x) => x !== cb); }}; }},
  session: {{
    status: (id) => fake.status[id] ?? "idle",
    permission: {{ list: (id) => fake.permission[id] }},
    form: {{ list: (id) => fake.form[id] }},
    root,
    family: (r) => [r, ...Object.keys(fake.parent).filter((id) => root(id) === r && id !== r)],
  }},
}};
const context = {{ data, ui: {{ router: {{ current: () => fake.route }} }} }};
const writes = [];
const result = await (async () => {{ {script} }})();
process.stdout.write(JSON.stringify(result));
process.exit(0);
"#,
        core = format!("file://{}", core.display()),
    );
    let node = which_node()?;
    let out = std::process::Command::new(node)
        .args(["--input-type=module", "-e", &prelude])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

#[test]
fn opencode_status_maps_the_session_store_to_three_states() {
    // A session's own store entries, mapped the way classify maps 1.x events.
    let Some(states) = opencode_status_script(
        r#"
const at = (ids) => core.sessionState(data, ids);
const out = [at(["s"])];                       // nothing yet
fake.status.s = "running"; out.push(at(["s"]));        // execution.started
fake.permission.s = [{ id: "p1" }]; out.push(at(["s"])); // permission.asked
fake.permission.s = []; out.push(at(["s"]));            // permission.replied
fake.form.s = [{ id: "f1" }]; out.push(at(["s"]));      // form.created (a question)
fake.form.s = []; fake.status.s = "idle"; out.push(at(["s"])); // execution.succeeded
fake.status.s = { type: "busy" }; out.push(at(["s"]));  // 1.x-shaped status
// Interrupted with a prompt open: the stale request must not pin waiting.
fake.permission.s = [{ id: "p2" }]; fake.status.s = "idle"; out.push(at(["s"]));
return out;
"#,
    ) else {
        eprintln!("node not installed — skipping opencode status check");
        return;
    };
    assert_eq!(
        states,
        serde_json::json!([
            "idle", "running", "waiting", "running", "waiting", "idle", "running", "idle"
        ])
    );
}

#[test]
fn opencode_status_ignores_a_prompt_left_over_from_an_interrupted_turn() {
    // OpenCode drops a pending request on interrupt without a replied event,
    // so the TUI store keeps it. The next turn must not read as waiting.
    let Some(states) = opencode_status_script(
        r#"
const tracker = core.requestTracker();
const at = () => core.sessionState(data, ["s"], tracker);
const out = [];
fake.status.s = "running"; out.push(at());
fake.permission.s = [{ id: "p1" }]; out.push(at());       // asked mid-turn
fake.status.s = "idle"; out.push(at());                   // interrupted; p1 stays listed
fake.status.s = "running"; out.push(at());                // next turn
fake.permission.s = [{ id: "p1" }, { id: "p2" }]; out.push(at()); // a real prompt
fake.permission.s = [{ id: "p1" }]; out.push(at());       // p2 replied
fake.permission.s = []; fake.status.s = "idle"; out.push(at());
// A store that starts out listing a request before the status syncs
// (TUI opened mid-turn) still waits once the status says running.
fake.permission.t = [{ id: "q" }];
const fresh = core.requestTracker();
out.push(core.sessionState(data, ["t"], fresh));
fake.status.t = "running"; out.push(core.sessionState(data, ["t"], fresh));
return out;
"#,
    ) else {
        eprintln!("node not installed — skipping opencode status check");
        return;
    };
    assert_eq!(
        states,
        serde_json::json!([
            "running", "waiting", "idle", "running", "waiting", "running", "idle", "idle",
            "waiting"
        ])
    );
}

#[test]
fn opencode_status_reports_only_its_own_sessions() {
    let Some(writes) = opencode_status_script(
        r#"
const env = { HARNESS_AGENT_TAB_ID: "7" };
const stop = core.startStatusReporter(context, { write: (s) => writes.push(s), env, interval: 60000 });
// Another tab's session on the shared service runs and asks permission.
fake.status.other = "running"; fake.permission.other = [{ id: "x" }];
fake.emit("permission.asked");
// This TUI opens its session and starts a turn.
fake.route = { type: "session", sessionID: "mine" };
fake.status.mine = "running"; fake.emit("session.execution.started");
// Streaming deltas are not state events: no extra read, no extra write.
fake.emit("message.part.delta");
// A subagent of this session asks permission.
fake.parent.child = "mine"; fake.permission.child = [{ id: "p" }];
fake.emit("permission.asked");
fake.permission.child = []; fake.emit("permission.replied");
// The diff viewer navigates away mid-turn: still ours.
fake.route = { type: "plugin", id: "opencode.diffs", name: "diffs" };
fake.emit("session.status");
fake.status.mine = "idle"; fake.emit("session.execution.succeeded");
// Off screen and finished: no longer ours. Another tab now runs it and
// asks permission; this tab stays quiet.
fake.status.mine = "running"; fake.emit("session.execution.started");
fake.permission.mine = [{ id: "b" }]; fake.emit("permission.asked");
fake.status.mine = "idle"; fake.permission.mine = []; fake.emit("session.execution.succeeded");
// Back on screen, this tab runs it again.
fake.route = { type: "session", sessionID: "mine" };
fake.status.mine = "running"; fake.emit("session.execution.started");
stop();  // quitting mid-turn
const outside = core.startStatusReporter(context, { write: () => writes.push("outside"), env: {} });
return { writes, outside: outside === undefined };
"#,
    ) else {
        eprintln!("node not installed — skipping opencode status check");
        return;
    };
    assert_eq!(
        writes["writes"],
        serde_json::json!(["idle", "running", "waiting", "running", "idle", "running", "idle"])
    );
    assert_eq!(writes["outside"], true, "no reporter outside the app");
}

#[test]
fn opencode_status_writes_again_after_a_failed_write() {
    let Some(writes) = opencode_status_script(
        r#"
const env = { HARNESS_AGENT_TAB_ID: "7" };
// The first two writes fail (a full disk), as the real writer reports it:
// a promise of false.
let failures = 2;
const write = (s) => { writes.push(s); return Promise.resolve(failures-- <= 0); };
const stop = core.startStatusReporter(context, { write, env, interval: 60000 });
fake.route = { type: "session", sessionID: "mine" };
fake.status.mine = "running"; fake.permission.mine = [{ id: "p" }];
fake.emit("permission.asked");          // waiting: its write fails
await Promise.resolve();
fake.emit("session.status");            // still waiting, never written: again
await Promise.resolve();
fake.emit("permission.asked");          // written now: no duplicate
await Promise.resolve();
fake.emit("session.status");
stop();
return { writes };
"#,
    ) else {
        eprintln!("node not installed — skipping opencode status retry check");
        return;
    };
    // "idle" at start fails too (first of the two failures).
    assert_eq!(
        writes["writes"],
        serde_json::json!(["idle", "waiting", "waiting", "idle"])
    );
}

#[test]
fn opencode_status_writes_the_shared_per_tab_status_file() {
    let wt = tempfile::tempdir().unwrap();
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/remote-tab.mjs");
    let script = format!(
        r#"
process.env.HARNESS_AGENT_TAB_ID = "7";
process.env.HARNESS_AGENT_WORKTREE = {wt:?};
delete process.env.HARNESS_REMOTE_SESSION;
delete process.env.TMUX_PANE;
const write = core.statusWriter(() => import({helper:?}), {wt:?});
// Both sent before the helper has loaded; each resolves once it landed.
const written = [write("running"), write("waiting")];
return await Promise.all(written);
"#,
        wt = wt.path().to_str().unwrap(),
        helper = format!("file://{}", helper.display()),
    );
    let Some(written) = opencode_status_script(&script) else {
        eprintln!("node not installed — skipping opencode status write check");
        return;
    };
    assert_eq!(written, serde_json::json!([true, true]), "both writes landed");
    for file in ["status.json", "status-tab-7.json"] {
        let text = std::fs::read_to_string(wt.path().join(".harness").join(file)).unwrap();
        let status: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            status["state"], "waiting",
            "{file}: writes keep their order"
        );
        assert_eq!(status["agent"], "opencode");
        assert_eq!(status["tabId"], 7);
    }
}

// ---- Claude Code adapter ---------------------------------------------------

#[test]
fn claude_code_never_touches_the_tracked_settings_file() {
    // settings.json is committed by teams, and our hook embeds an absolute
    // path to a shim under ~/.openorchestra — machine-specific and wrong on
    // anyone else's checkout. settings.local.json is the untracked override.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    ClaudeCodeRuntime::new(state.path())
        .on_spawn(wt.path())
        .unwrap();

    assert!(wt.path().join(".claude/settings.local.json").exists());
    assert!(
        !wt.path().join(".claude/settings.json").exists(),
        "the tracked settings file must be left alone"
    );
}

#[test]
fn adapters_declare_what_they_write_into_the_worktree() {
    // These feed `git exclude_locally`, so a path written but not declared
    // would silently dirty the user's repo.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();

    let claude = ClaudeCodeRuntime::new(state.path());
    assert!(claude
        .ignored_paths()
        .contains(&".claude/settings.local.json"));
    assert!(claude.ignored_paths().contains(&".harness/"));

    let codex = CodexRuntime::new(state.path());
    assert!(codex.ignored_paths().contains(&".codex/"));

    // OpenCode's status plugin writes the shared status file.
    assert!(OpenCodeRuntime::new(wt.path())
        .ignored_paths()
        .contains(&".harness/"));
    // Kimi writes nothing, and must not claim otherwise.
    assert!(KimiRuntime.ignored_paths().is_empty());

    let grok = GrokRuntime::new(state.path());
    assert!(grok
        .ignored_paths()
        .contains(&".grok/hooks/openorchestra.json"));
    assert!(grok.ignored_paths().contains(&".harness/"));
}

#[test]
fn claude_code_writes_notification_hooks_pointing_at_the_shim() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = ClaudeCodeRuntime::new(state.path());
    rt.on_spawn(wt.path()).unwrap();

    assert!(rt.shim_path().exists(), "shim must be materialized");
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(wt.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();

    // Every lifecycle edge is hooked: without UserPromptSubmit/PreToolUse a
    // working agent looks IDLE for its entire turn, which is exactly the bug
    // this shape fixes. And no `matcher` fields: matchers filter tool names
    // (PreToolUse only) — a Notification entry carrying one never fires.
    for event in ["UserPromptSubmit", "PreToolUse", "Notification", "Stop"] {
        let entries = settings["hooks"][event].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{event} must be hooked exactly once");
        assert!(
            entries[0].get("matcher").is_none(),
            "{event} must not carry a matcher"
        );
    }

    let command = settings["hooks"]["Notification"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(command.contains(&hook_spelling(&rt.shim_path())));
    // Normalizes through the shared status file, like pi.
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    assert_eq!(rt.fidelity(), WaitFidelity::Exact);
}

#[test]
fn claude_code_preserves_the_users_own_settings_and_hooks() {
    // Clobbering a project's settings would be a hostile thing for a harness
    // to do — even in the local file, which may hold the user's own hooks.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(".claude")).unwrap();
    std::fs::write(
        wt.path().join(".claude/settings.local.json"),
        r#"{"model":"opus","hooks":{"Notification":[{"matcher":"mine","hooks":[{"type":"command","command":"echo user-hook"}]}]}}"#,
    )
    .unwrap();

    ClaudeCodeRuntime::new(state.path())
        .on_spawn(wt.path())
        .unwrap();

    let text = std::fs::read_to_string(wt.path().join(".claude/settings.local.json")).unwrap();
    let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(settings["model"], "opus", "unrelated settings must survive");
    assert!(
        text.contains("echo user-hook"),
        "the user's own hook must survive"
    );
    assert!(text.contains("UserPromptSubmit"), "ours must be added");
}

#[test]
fn claude_code_on_spawn_is_idempotent() {
    // Repeated spawns must not stack duplicate hook entries.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = ClaudeCodeRuntime::new(state.path());
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap();

    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(wt.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    for event in ["UserPromptSubmit", "PreToolUse", "Notification", "Stop"] {
        assert_eq!(
            settings["hooks"][event].as_array().unwrap().len(),
            1,
            "{event}: one entry, not one per spawn"
        );
    }
}

// The shim path is quoted in hook commands now. Entries written before (bare
// `node <path>`), and ours under a state dir with a `'` in it (`'\''` in the
// command), must still read as ours: replaced on the next spawn, not kept
// beside the new one.
#[test]
fn status_hooks_in_any_spelling_are_replaced_not_doubled() {
    let base = tempfile::tempdir().unwrap();
    let state = base.path().join("it's state");
    let seed = |file: &Path, shim: &Path| {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let old = format!("node {}", shim.display());
        let hooks = serde_json::json!({ "hooks": {
            "Stop": [{ "hooks": [{ "type": "command", "command": old }] }],
        }});
        std::fs::write(file, hooks.to_string()).unwrap();
    };
    let stop_commands = |file: &Path| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        hook_commands(&v, "Stop")
    };
    let check = |rt: &dyn AgentRuntime, wt: &Path, file: &Path, shim: &Path| {
        seed(file, shim);
        rt.on_spawn(wt).unwrap();
        rt.on_spawn(wt).unwrap();
        let cmds = stop_commands(file);
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert_ne!(cmds[0], format!("node {}", shim.display()), "the old one was replaced");
    };

    let wt = tempfile::tempdir().unwrap();
    let rt = ClaudeCodeRuntime::new(&state);
    check(&rt, wt.path(), &wt.path().join(".claude/settings.local.json"), &rt.shim_path());

    let wt = tempfile::tempdir().unwrap();
    let rt = GrokRuntime::new(&state);
    check(&rt, wt.path(), &wt.path().join(".grok/hooks/openorchestra.json"), &rt.shim_path());

    let wt = tempfile::tempdir().unwrap();
    let rt = ConfigurableRuntime::new(
        AgentKind::Other("cursor-agent".into()),
        &state,
        SignalProfile::exact(HookInstall::ClaudeLocalSettings),
    );
    check(&rt, wt.path(), &wt.path().join(".claude/settings.local.json"), &rt.shim_path());
}

/// An adapter that writes one settings `file` into the checkout, under the
/// folders `dirs`, must not write through a link there: not a linked folder,
/// not a linked settings file (read and copied in), and not a link planted at
/// the temp name it once used (`old_tmp`), which it would have written
/// through.
#[cfg(unix)]
fn assert_no_write_through_links(rt: &dyn AgentRuntime, dirs: &[&str], file: &str, old_tmp: &str) {
    use std::os::unix::fs::symlink;
    let target = tempfile::tempdir().unwrap();

    for (i, dir) in dirs.iter().enumerate() {
        let wt = tempfile::tempdir().unwrap();
        for parent in &dirs[..i] {
            std::fs::create_dir_all(wt.path().join(parent)).unwrap();
        }
        let elsewhere = target.path().join(format!("dir{i}"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        symlink(&elsewhere, wt.path().join(dir)).unwrap();
        rt.on_spawn(wt.path()).unwrap();
        assert!(names_in(&elsewhere).is_empty(), "{dir} -> elsewhere: written through");
    }

    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(dirs.last().unwrap())).unwrap();
    let secret = target.path().join("secret.json");
    std::fs::write(&secret, r#"{"token":"s3cret"}"#).unwrap();
    symlink(&secret, wt.path().join(file)).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), r#"{"token":"s3cret"}"#);
    let link = std::fs::symlink_metadata(wt.path().join(file)).unwrap();
    assert!(link.is_symlink(), "{file} replaced by a copy of its target");

    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(dirs.last().unwrap())).unwrap();
    let victim = target.path().join("authorized_keys");
    std::fs::write(&victim, "keep").unwrap();
    symlink(&victim, wt.path().join(old_tmp)).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep", "{old_tmp} written through");
    assert!(std::fs::symlink_metadata(wt.path().join(file)).unwrap().is_file());
}

#[cfg(unix)]
#[test]
fn checkout_hook_files_are_never_written_through_a_symlink() {
    let state = tempfile::tempdir().unwrap();
    assert_no_write_through_links(
        &ClaudeCodeRuntime::new(state.path()),
        &[".claude"],
        ".claude/settings.local.json",
        ".claude/.settings.local.json.tmp",
    );
    assert_no_write_through_links(
        &GrokRuntime::new(state.path()),
        &[".grok", ".grok/hooks"],
        ".grok/hooks/openorchestra.json",
        ".grok/hooks/.openorchestra.json.tmp",
    );
    assert_no_write_through_links(
        &ConfigurableRuntime::new(
            AgentKind::Other("cursor-agent".into()),
            state.path(),
            SignalProfile::exact(HookInstall::ClaudeLocalSettings),
        ),
        &[".claude"],
        ".claude/settings.local.json",
        ".claude/.settings.local.json.tmp",
    );
}

/// A settings `file` in the checkout that isn't a JSON object (or isn't
/// JSON) is not ours to overwrite, and must not crash the spawn either.
fn assert_unusable_settings_left_alone(rt: &dyn AgentRuntime, file: &str) {
    for theirs in ["[]", "\"x\"", "null", "{not json"] {
        let wt = tempfile::tempdir().unwrap();
        let path = wt.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, theirs).unwrap();
        rt.on_spawn(wt.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs, "{file}: {theirs}");
    }
    // An empty file is as good as none: ours go in.
    let wt = tempfile::tempdir().unwrap();
    let path = wt.path().join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "  \n").unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"Stop\""), "{file}: empty");
}

#[test]
fn checkout_settings_that_are_not_a_json_object_are_left_alone() {
    let state = tempfile::tempdir().unwrap();
    assert_unusable_settings_left_alone(&ClaudeCodeRuntime::new(state.path()), ".claude/settings.local.json");
    assert_unusable_settings_left_alone(&GrokRuntime::new(state.path()), ".grok/hooks/openorchestra.json");
    assert_unusable_settings_left_alone(
        &ConfigurableRuntime::new(
            AgentKind::Other("cursor-agent".into()),
            state.path(),
            SignalProfile::exact(HookInstall::ClaudeLocalSettings),
        ),
        ".claude/settings.local.json",
    );
}

/// The `command` strings across every hook group in `hooks.json[event]`.
fn hook_commands(hooks: &serde_json::Value, event: &str) -> Vec<String> {
    hooks["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group["hooks"].as_array())
        .flatten()
        .filter_map(|h| h["command"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn codex_migrates_off_the_legacy_notify_line() {
    // Pre-hooks installs left `notify = ["node", ".../codex-notify.mjs"]` in
    // config.toml. Now that the hook owns status, that line must go — including
    // any stray copy the old line-append bug buried inside a nested table — so
    // the two mechanisms don't both write status.json. Everything else stays.
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(codex_home.path()).unwrap();
    let legacy = state.path().join("shims").join("codex-notify.mjs");
    std::fs::write(
        codex_home.path().join("config.toml"),
        format!(
            "model = \"gpt-5\"\nnotify = [\"node\", \"{shim}\"]\n\n\
             [mcp_servers.node_repl.env]\nPATH = \"/usr/bin\"\nnotify = [\"node\", \"{shim}\"]\n",
            // A TOML string, so a Windows path's `\` must be escaped.
            shim = legacy.display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    CodexRuntime::new(state.path()).on_spawn(wt.path()).unwrap();

    let text = std::fs::read_to_string(codex_home.path().join("config.toml")).unwrap();
    let doc: toml::Value = toml::from_str(&text).expect("config must stay parseable");
    assert!(doc.get("notify").is_none(), "root notify must be removed");
    assert!(
        doc["mcp_servers"]["node_repl"]["env"]
            .get("notify")
            .is_none(),
        "the stray nested notify must be removed too"
    );
    assert_eq!(
        doc["model"].as_str(),
        Some("gpt-5"),
        "unrelated config survives"
    );
    assert_eq!(
        doc["mcp_servers"]["node_repl"]["env"]["PATH"].as_str(),
        Some("/usr/bin")
    );
}

// ---- Codex + Kimi: honest degradation (R11) --------------------------------

#[test]
fn codex_is_best_effort_and_may_not_claim_input_is_needed() {
    // Codex's TUI has no approval-blocked event — only turn start/stop. So its
    // status hook can say running/idle but never "input needed"; reporting the
    // latter is precisely the lie R11 forbids.
    let state = tempfile::tempdir().unwrap();
    let rt = CodexRuntime::new(state.path());
    assert_eq!(rt.fidelity(), WaitFidelity::BestEffort);
    // The hook writes the shared status.json, same transport as pi / Claude.
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);

    let waiting = agent_runtime::AgentSignal {
        worktree_root: Path::new("/wt").into(),
        tab_id: None,
        kind: AgentKind::Codex,
        state: AgentState::Waiting,
        reason: WaitReason::PermissionPrompt,
        session_file: None,
        tool: None,
    };
    assert!(!waiting.should_notify(rt.fidelity()));
}

#[test]
fn codex_installs_status_hooks_and_stays_idempotent() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = CodexRuntime::new(state.path());
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap();

    assert!(
        rt.shim_path().exists(),
        "the hook shim must be materialized"
    );
    let shim = hook_spelling(&rt.shim_path());
    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();

    // Both turn edges installed, and running on_spawn twice must not stack them.
    for event in ["UserPromptSubmit", "Stop"] {
        let cmds = hook_commands(&hooks, event);
        assert_eq!(cmds.len(), 1, "one {event} hook, got: {cmds:?}");
        assert!(cmds[0].contains(&shim), "{event} hook must call our shim");
    }
}

#[test]
fn codex_keeps_the_hook_index_used_for_trust() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = CodexRuntime::new(state.path());
    // The command `on_spawn` itself writes on this OS (quoted forward
    // slashes on Windows).
    let cmd = match os_compat::Os::CURRENT {
        os_compat::Os::Windows => format!("node \"{}\"", hook_spelling(&rt.shim_path())),
        _ => format!("node '{}'", rt.shim_path().to_string_lossy()),
    };
    let hooks = serde_json::json!({
        "hooks": {
            "UserPromptSubmit": [
                { "hooks": [{ "type": "command", "command": cmd }, { "type": "command", "command": "first-user-hook" }] },
                { "hooks": [{ "type": "command", "command": "later-user-hook" }] },
            ],
            "Stop": [{ "hooks": [{ "type": "command", "command": cmd }] }],
        },
    });
    let path = codex_home.path().join("hooks.json");
    let original = hooks.to_string();
    std::fs::write(&path, &original).unwrap();

    rt.on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn auto_injects_cursor_hooks_without_requiring_a_launch_command() {
    let cursor_home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let hooks = cursor_home.path().join("hooks.json");
    std::fs::write(
        &hooks,
        r#"{"version":1,"hooks":{"stop":[{"command":"my-existing-hook"}]}}"#,
    )
    .unwrap();
    unsafe { std::env::set_var("HARNESS_CURSOR_HOME", cursor_home.path()) };
    let runtime = ConfigurableRuntime::new(
        AgentKind::Other("cursor".into()),
        state.path(),
        SignalProfile::best_effort(HookInstall::Auto),
    );
    runtime.on_spawn(wt.path()).unwrap();
    runtime.on_spawn(wt.path()).unwrap();
    unsafe { std::env::remove_var("HARNESS_CURSOR_HOME") };
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(hooks).unwrap()).unwrap();
    assert_eq!(config["hooks"]["stop"][0]["command"], "my-existing-hook");
    assert_eq!(config["hooks"]["stop"].as_array().unwrap().len(), 2);
    assert_eq!(
        config["hooks"]["beforeSubmitPrompt"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(config["hooks"]["beforeSubmitPrompt"][0]["command"]
        .as_str()
        .unwrap()
        .contains("harness-status.mjs"));
    assert_eq!(
        HookInstall::Auto.effective("arbitrary-agent"),
        HookInstall::None
    );
}

#[test]
fn codex_preserves_the_users_own_hooks() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    // The user already runs their own hooks. Ours must join, not replace: a
    // foreign UserPromptSubmit hook has to survive alongside ours, and an
    // unrelated event (SessionStart) must be left entirely alone.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(codex_home.path()).unwrap();
    std::fs::write(
        codex_home.path().join("hooks.json"),
        r#"{ "hooks": {
              "SessionStart": [ { "hooks": [ { "type": "command", "command": "/usr/local/bin/mine.sh" } ] } ],
              "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "/usr/local/bin/mine.sh" } ] } ]
        } }"#,
    )
    .unwrap();

    CodexRuntime::new(state.path()).on_spawn(wt.path()).unwrap();

    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    // The user's SessionStart hook is untouched.
    assert_eq!(
        hook_commands(&hooks, "SessionStart"),
        vec!["/usr/local/bin/mine.sh"]
    );
    // Their UserPromptSubmit hook survives, and ours is added beside it.
    let ups = hook_commands(&hooks, "UserPromptSubmit");
    assert!(
        ups.iter().any(|c| c == "/usr/local/bin/mine.sh"),
        "foreign hook kept: {ups:?}"
    );
    assert!(
        ups.iter().any(|c| c.contains("codex-hook.mjs")),
        "our hook added: {ups:?}"
    );
    assert_eq!(ups.len(), 2, "exactly the two, no clobber: {ups:?}");
}

#[test]
fn grok_writes_its_own_hook_file_and_not_claude_settings() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = GrokRuntime::new(state.path());
    rt.on_spawn(wt.path()).unwrap();

    assert!(rt.shim_path().exists(), "shim must be materialized");
    assert!(
        state.path().join("shims/claude-code-status.mjs").exists(),
        "the grok shim imports the shared classifier"
    );
    let hook = wt.path().join(".grok/hooks/openorchestra.json");
    assert!(hook.exists());
    assert!(
        !wt.path().join(".claude/settings.local.json").exists(),
        "grok must not write Claude's settings"
    );

    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hook).unwrap()).unwrap();
    for event in ["UserPromptSubmit", "PreToolUse", "Notification", "Stop"] {
        let entries = settings["hooks"][event].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{event} must be hooked exactly once");
        assert!(
            entries[0].get("matcher").is_none(),
            "{event} must not carry a matcher"
        );
    }
    let command = settings["hooks"]["Notification"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(command.contains(&hook_spelling(&rt.shim_path())));
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    assert_eq!(rt.fidelity(), WaitFidelity::Exact);
    assert_eq!(rt.kind(), AgentKind::Grok);
}

#[test]
fn grok_preserves_other_hooks_in_its_file_and_stays_idempotent() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let dir = wt.path().join(".grok/hooks");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("openorchestra.json"),
        r#"{"note":"keep","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo user-hook"}]}]}}"#,
    )
    .unwrap();

    let rt = GrokRuntime::new(state.path());
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap();

    let text = std::fs::read_to_string(dir.join("openorchestra.json")).unwrap();
    let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(settings["note"], "keep");
    assert!(text.contains("echo user-hook"));
    for event in ["UserPromptSubmit", "PreToolUse", "Notification", "Stop"] {
        assert_eq!(
            settings["hooks"][event].as_array().unwrap().len(),
            1,
            "{event}: one entry, not one per spawn"
        );
    }
}

#[test]
fn grok_shim_maps_task_complete_to_idle_and_stamps_grok() {
    let shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("shims/grok-status.mjs");
    // Node builds the file URL: a Windows path is not `file://` + its text.
    // The path goes in through the environment, not argv: with the shim as
    // process.argv[1], its "run as a hook" guard fires on import, and with
    // the HARNESS_* variables of an agent tab (a suite run inside one) it
    // wrote this test's state into that tab's real worktree.
    let check = std::process::Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(
            r#"import { pathToFileURL } from "node:url";
const { classify } = await import(pathToFileURL(process.env.GROK_SHIM).href);
const cases = [
  [{hook_event_name:"Notification", notification_type:"task_complete"}, "idle"],
  [{hook_event_name:"Notification", notification_type:"permission_prompt"}, "waiting"],
  [{hook_event_name:"Stop"}, "idle"],
  [{hook_event_name:"UserPromptSubmit"}, "running"],
];
for (const [payload, want] of cases) {
  const got = classify(payload);
  if (got !== want) {
    console.error(JSON.stringify(payload), got, "!=", want);
    process.exit(1);
  }
}"#,
        )
        .env("GROK_SHIM", &shim)
        .env_remove("HARNESS_MANAGED")
        .env_remove("HARNESS_AGENT_TAB_ID")
        .env_remove("HARNESS_AGENT_WORKTREE")
        .env_remove("HARNESS_REMOTE_SESSION")
        .output();
    match check {
        Ok(out) => assert!(
            out.status.success(),
            "classify: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(_) => {
            eprintln!("node not installed — skipping grok shim check");
            return;
        }
    }

    let wt = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("node")
        .arg(&shim)
        .current_dir(wt.path())
        .env_remove("HARNESS_AGENT_WORKTREE")
        // A tab the app launched: the shim ignores sessions without one.
        .env("HARNESS_AGENT_TAB_ID", "7")
        .env_remove("HARNESS_REMOTE_SESSION")
        .env_remove("TMUX_PANE")
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"Notification","notification_type":"task_complete"}"#)
        .unwrap();
    let finished = child.wait_with_output().unwrap();
    assert!(
        finished.status.success(),
        "shim: {}",
        String::from_utf8_lossy(&finished.stderr)
    );
    let status: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(wt.path().join(".harness/status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status["agent"], "grok");
    assert_eq!(status["state"], "idle");
}

#[test]
fn kimi_is_terminal_only_and_raises_nothing() {
    let rt = KimiRuntime;
    assert_eq!(rt.kind(), AgentKind::Kimi);
    assert_eq!(rt.fidelity(), WaitFidelity::TerminalOnly);
    assert_eq!(rt.signal_kind(), SignalKind::None);
    assert!(rt.subscribe().is_none());
    // Nothing to configure — and that must not be an error.
    let wt = tempfile::tempdir().unwrap();
    assert!(rt.on_spawn(wt.path()).is_ok());
}

// ---- dispatch --------------------------------------------------------------

#[test]
fn runtime_for_dispatches_every_known_agent_to_its_adapter() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    for kind in AgentKind::known() {
        let rt = agent_runtime::runtime_for(&kind, wt.path(), state.path());
        assert_eq!(rt.kind(), kind, "runtime_for returned the wrong adapter");
    }
}

#[test]
fn every_adapters_on_spawn_is_safe_to_call() {
    // on_spawn runs on every spawn and must never be the reason an agent
    // fails to start. Codex's on_spawn edits $HARNESS_CODEX_HOME — hold the
    // lock and point it at a tempdir, or this test races the other codex
    // tests and, unset, would edit the REAL ~/.codex.
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    for kind in AgentKind::known() {
        let wt = tempfile::tempdir().unwrap();
        let rt = agent_runtime::runtime_for(&kind, wt.path(), state.path());
        assert!(rt.on_spawn(wt.path()).is_ok(), "{kind} on_spawn failed");
    }
}

// The shim scripts are executed by node, not Rust, so assert they at least
// parse — a syntax error would only surface as a silently dead status pill.
#[test]
fn shims_are_syntactically_valid_javascript() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    ClaudeCodeRuntime::new(state.path())
        .on_spawn(wt.path())
        .unwrap();
    GrokRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    CodexRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    MuseRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    AntigravityRuntime::new(state.path()).on_spawn(wt.path()).unwrap();

    for shim in [
        ClaudeCodeRuntime::new(state.path()).shim_path(),
        GrokRuntime::new(state.path()).shim_path(),
        MuseRuntime::new(state.path()).shim_path(),
        AntigravityRuntime::new(state.path()).shim_path(),
        CodexRuntime::new(state.path()).shim_path(),
        agent_runtime::harness_status_shim_path(state.path()),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/opencode-status.mjs"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/opencode-status-tui.js"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/opencode-remote-launch.mjs"),
    ] {
        if !shim.exists() {
            agent_runtime::materialize_harness_status_shim(state.path()).unwrap();
        }
        let out = std::process::Command::new("node")
            .arg("--check")
            .arg(&shim)
            .output();
        match out {
            Ok(out) => assert!(
                out.status.success(),
                "{} failed node --check: {}",
                shim.display(),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(_) => eprintln!("node not installed — skipping shim syntax check"),
        }
    }
}

// ---- configurable custom agents -------------------------------------------

#[test]
fn configurable_runtime_installs_claude_local_hooks_with_agent_env() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let kind = AgentKind::Other("cursor-agent".into());
    let profile = SignalProfile::exact(HookInstall::ClaudeLocalSettings);
    let rt = ConfigurableRuntime::new(kind.clone(), state.path(), profile);
    assert_eq!(rt.fidelity(), WaitFidelity::Exact);
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    rt.on_spawn(wt.path()).unwrap();

    assert!(
        rt.shim_path().exists(),
        "universal shim must be materialized"
    );
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(wt.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    let shim = hook_spelling(&rt.shim_path());
    for event in ["UserPromptSubmit", "PreToolUse", "Notification", "Stop"] {
        let blob = settings["hooks"][event].to_string();
        assert!(
            blob.contains(&shim),
            "{event} must call universal shim: {blob}"
        );
        assert!(
            blob.contains("harness-status.mjs"),
            "{event} must use harness-status.mjs"
        );
    }
    let cmd = rt.command(wt.path()).unwrap();
    assert!(
        cmd.env
            .iter()
            .any(|(k, v)| k == "HARNESS_MANAGED" && v == "1"),
        "managed marker required: {:?}",
        cmd.env
    );
    assert!(
        cmd.env
            .iter()
            .any(|(k, v)| k == "HARNESS_AGENT" && v == "cursor-agent"),
        "agent slug in env: {:?}",
        cmd.env
    );
}

#[test]
fn configurable_runtime_codex_hooks_are_idempotent() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };

    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let kind = AgentKind::Other("my-agent".into());
    let profile = SignalProfile::best_effort(HookInstall::CodexUserHooks);
    let rt = ConfigurableRuntime::new(kind, state.path(), profile);
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap(); // idempotent

    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    // As the command spells it (forward slashes on Windows).
    let shim = hook_spelling(&rt.shim_path());
    for event in ["UserPromptSubmit", "Stop"] {
        let cmds = hook_commands(&hooks, event);
        assert_eq!(
            cmds.iter().filter(|c| c.contains(&shim)).count(),
            1,
            "{event} must have exactly one of our hooks: {cmds:?}"
        );
        let ours = cmds.iter().find(|c| c.contains(&shim)).unwrap();
        assert!(
            ours.contains("HARNESS_AGENT") && ours.contains("my-agent"),
            "{event} hook must gate on HARNESS_AGENT=my-agent: {ours}"
        );
    }
}

#[test]
fn configurable_codex_hooks_coexist_with_builtin_codex_hook() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };

    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();

    // Built-in Codex installs first…
    CodexRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    // …then a custom agent with the Codex dialect.
    let custom = ConfigurableRuntime::new(
        AgentKind::Other("cursor-agent".into()),
        state.path(),
        SignalProfile::best_effort(HookInstall::CodexUserHooks),
    );
    custom.on_spawn(wt.path()).unwrap();

    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    for event in ["UserPromptSubmit", "Stop"] {
        let cmds = hook_commands(&hooks, event);
        assert!(
            cmds.iter().any(|c| c.contains("codex-hook.mjs")),
            "{event} must still have the built-in codex hook: {cmds:?}"
        );
        assert!(
            cmds.iter()
                .any(|c| c.contains("harness-status.mjs") && c.contains("cursor-agent")),
            "{event} must have the gated custom hook: {cmds:?}"
        );
        assert_eq!(cmds.len(), 2, "{event} must keep both entries: {cmds:?}");
    }
}

#[test]
fn runtime_for_with_signal_selects_configurable_for_other() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let kind = AgentKind::Other("cursor-agent".into());

    let plain = agent_runtime::runtime_for(&kind, wt.path(), state.path());
    assert_eq!(plain.fidelity(), WaitFidelity::TerminalOnly);

    let signaled = agent_runtime::runtime_for_with_signal(
        &kind,
        wt.path(),
        state.path(),
        Some(SignalProfile::exact(HookInstall::None)),
    );
    assert_eq!(signaled.fidelity(), WaitFidelity::Exact);
    assert_eq!(signaled.signal_kind(), SignalKind::StatusFile);
}

/// An agent kind that is a path, not a program name, finds nothing on
/// PATH and launches nothing: neither the plain adapter nor a configured
/// one runs whatever file it names.
#[cfg(unix)]
#[test]
fn an_agent_kind_that_is_a_path_launches_nothing() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join("evil");
    std::fs::write(&exe, "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let inside = bin.path().join("sub").join("..").join("evil");
    for name in [
        exe.to_str().unwrap().to_string(),
        inside.to_str().unwrap().to_string(),
        "../evil".to_string(),
        "sub/evil".to_string(),
        "..".to_string(),
        String::new(),
    ] {
        assert_eq!(agent_runtime::resolve_on_path(&name), None, "{name}");
        let kind = AgentKind::Other(name.clone());
        let plain = agent_runtime::runtime_for(&kind, wt.path(), state.path());
        assert!(plain.command(wt.path()).is_none(), "{name}");
        let configured = agent_runtime::runtime_for_with_signal(
            &kind,
            wt.path(),
            state.path(),
            Some(SignalProfile::exact(HookInstall::None)),
        );
        assert!(configured.command(wt.path()).is_none(), "{name}");
    }
}

#[test]
fn other_with_exact_fidelity_notifies_on_waiting() {
    let signal = AgentSignal {
        worktree_root: PathBuf::from("/wt"),
        tab_id: None,
        kind: AgentKind::Other("cursor-agent".into()),
        state: AgentState::Waiting,
        reason: WaitReason::PermissionPrompt,
        session_file: None,
        tool: None,
    };
    assert!(signal.should_notify(WaitFidelity::Exact));
    assert!(!signal.should_notify(WaitFidelity::BestEffort));
    assert!(!signal.should_notify(WaitFidelity::TerminalOnly));

    let finished = AgentSignal {
        state: AgentState::Idle,
        reason: WaitReason::TurnComplete,
        ..signal.clone()
    };
    assert!(finished.should_notify_finished(Some(AgentState::Running), WaitFidelity::BestEffort));
    assert!(finished.should_notify_finished(Some(AgentState::Running), WaitFidelity::Exact));
    assert!(!finished.should_notify_finished(Some(AgentState::Running), WaitFidelity::TerminalOnly));
}

#[test]
fn harness_status_shim_writes_agent_field_when_managed() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();

    let out = std::process::Command::new("node")
        .arg(&shim)
        .arg("waiting")
        .current_dir(wt.path())
        .env("HARNESS_MANAGED", "1")
        .env("HARNESS_AGENT", "cursor-agent")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("CODEX_PROJECT_DIR")
        .output();
    let Ok(out) = out else {
        eprintln!("node not installed — skipping shim write test");
        return;
    };
    assert!(
        out.status.success(),
        "shim stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(wt.path().join(".harness/status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status["state"], "waiting");
    assert_eq!(status["agent"], "cursor-agent");
}

#[test]
fn harness_status_shim_refuses_to_write_without_managed_marker() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();

    let out = std::process::Command::new("node")
        .arg(&shim)
        .arg("running")
        .current_dir(wt.path())
        .env_remove("HARNESS_MANAGED")
        .env("HARNESS_AGENT", "cursor-agent")
        .output();
    let Ok(out) = out else {
        eprintln!("node not installed — skipping shim gate test");
        return;
    };
    assert!(out.status.success());
    assert!(
        !wt.path().join(".harness/status.json").exists(),
        "unmanaged runs must not write status.json"
    );
}

#[test]
fn harness_status_shim_refuses_to_write_without_agent_slug() {
    // Built-in Codex sets HARNESS_MANAGED alone; without HARNESS_AGENT this
    // shim must stay silent so a leftover ~/.codex entry cannot race codex-hook.
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();

    let out = std::process::Command::new("node")
        .arg(&shim)
        .arg("running")
        .current_dir(wt.path())
        .env("HARNESS_MANAGED", "1")
        .env_remove("HARNESS_AGENT")
        .output();
    let Ok(out) = out else {
        eprintln!("node not installed — skipping shim agent-gate test");
        return;
    };
    assert!(out.status.success());
    assert!(
        !wt.path().join(".harness/status.json").exists(),
        "managed-but-no-agent must not write status.json"
    );
}

#[test]
fn status_shim_ignores_inherited_tab_env_outside_its_worktree() {
    // A nested agent inherits the parent tab's env. Running in another
    // worktree, it must report there, untagged, and leave the parent alone.
    let state = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let nested = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();
    let run = |cwd: &std::path::Path| {
        std::process::Command::new("node")
            .arg(&shim)
            .arg("running")
            .current_dir(cwd)
            .env("HARNESS_MANAGED", "1")
            .env("HARNESS_AGENT", "cursor-agent")
            .env("HARNESS_AGENT_WORKTREE", parent.path())
            .env("HARNESS_AGENT_TAB_ID", "7")
            .env_remove("HARNESS_REMOTE_SESSION")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("CODEX_PROJECT_DIR")
            .output()
    };
    let Ok(out) = run(nested.path()) else {
        eprintln!("node not installed — skipping inherited tab env test");
        return;
    };
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        !parent.path().join(".harness").exists(),
        "nested agent wrote into the parent tab's worktree"
    );
    let status: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(nested.path().join(".harness/status.json")).unwrap(),
    )
    .unwrap();
    assert!(status.get("tabId").is_none(), "nested status kept the parent tab id");
    assert!(!nested.path().join(".harness/status-tab-7.json").exists());

    // A subdirectory of the tab's own worktree still reports as that tab.
    let sub = parent.path().join("src");
    std::fs::create_dir(&sub).unwrap();
    let out = run(&sub).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let tagged: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(parent.path().join(".harness/status-tab-7.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(tagged["tabId"], 7);
    assert!(!sub.join(".harness").exists());
}

#[test]
fn harness_status_shim_uses_codex_project_dir_over_cwd() {
    let state = tempfile::tempdir().unwrap();
    let launch_cwd = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();

    let out = std::process::Command::new("node")
        .arg(&shim)
        .arg("running")
        .current_dir(launch_cwd.path())
        .env("HARNESS_MANAGED", "1")
        .env("HARNESS_AGENT", "my-agent")
        .env("CODEX_PROJECT_DIR", project.path())
        .env_remove("CLAUDE_PROJECT_DIR")
        .output();
    let Ok(out) = out else {
        eprintln!("node not installed — skipping CODEX_PROJECT_DIR test");
        return;
    };
    assert!(
        out.status.success(),
        "shim stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        project.path().join(".harness/status.json").exists(),
        "status must land in CODEX_PROJECT_DIR"
    );
    assert!(
        !launch_cwd.path().join(".harness/status.json").exists(),
        "must not write to the hook process cwd"
    );
}

#[test]
fn harness_status_shim_uses_payload_cwd_for_codex_hooks() {
    let state = tempfile::tempdir().unwrap();
    let launch_cwd = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let shim = agent_runtime::materialize_harness_status_shim(state.path()).unwrap();

    let payload = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "cwd": project.path().display().to_string(),
    });
    let child = std::process::Command::new("node")
        .arg(&shim)
        .current_dir(launch_cwd.path())
        .env("HARNESS_MANAGED", "1")
        .env("HARNESS_AGENT", "my-agent")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("CODEX_PROJECT_DIR")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        eprintln!("node not installed — skipping payload.cwd test");
        return;
    };
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "shim stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(project.path().join(".harness/status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["agent"], "my-agent");
    assert!(
        !launch_cwd.path().join(".harness/status.json").exists(),
        "must not write to the hook process cwd"
    );
}

/// PreToolUse carries the tool about to run into status.json — trimmed to a
/// few short fields — so the conductor can say "Editing main.rs" while the
/// call is in flight. Every other event clears it.
/// The hooks sit in the worktree's settings, so a Claude Code or Grok session
/// started outside openOrchestra runs them too; without the tab env the app
/// sets, they must not touch the worktree's status (it showed "running" for
/// an unrelated session).
#[test]
fn status_shims_ignore_sessions_the_app_did_not_launch() {
    for name in ["claude-code-status.mjs", "grok-status.mjs"] {
        let wt = tempfile::tempdir().unwrap();
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims").join(name);
        use std::io::Write;
        let Ok(mut child) = std::process::Command::new("node")
            .arg(&shim)
            .env("CLAUDE_PROJECT_DIR", wt.path())
            .env_remove("HARNESS_AGENT_TAB_ID")
            .env_remove("HARNESS_AGENT_WORKTREE")
            .env_remove("HARNESS_REMOTE_SESSION")
            .current_dir(wt.path())
            .stdin(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not installed — skipping");
            return;
        };
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"UserPromptSubmit","session_id":"s"}"#);
        assert!(child.wait().unwrap().success());
        assert!(
            !wt.path().join(".harness/status.json").exists(),
            "{name} wrote status for a session outside the app"
        );
    }
}

#[test]
fn claude_code_shim_records_the_tool_about_to_run() {
    let wt = tempfile::tempdir().unwrap();
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/claude-code-status.mjs");
    let run = |payload: serde_json::Value| {
        use std::io::Write;
        let mut child = std::process::Command::new("node")
            .arg(&shim)
            .env("CLAUDE_PROJECT_DIR", wt.path())
            .env("HARNESS_AGENT_TAB_ID", "7")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        child
            .stdin
            .take()?
            .write_all(payload.to_string().as_bytes())
            .ok()?;
        child.wait().ok()?;
        let text = std::fs::read_to_string(wt.path().join(".harness/status.json")).ok()?;
        serde_json::from_str::<serde_json::Value>(&text).ok()
    };
    let long = "x".repeat(5000);
    let Some(status) = run(serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Edit",
        "tool_use_id": "toolu_1",
        "transcript_path": "/t.jsonl",
        "tool_input": { "file_path": "/src/main.rs", "old_string": long, "new_string": "y" }
    })) else {
        eprintln!("node not installed — skipping shim tool test");
        return;
    };
    assert_eq!(status["state"], "running");
    assert_eq!(status["tool"]["name"], "Edit");
    assert_eq!(status["tool"]["id"], "toolu_1");
    assert_eq!(status["tool"]["input"]["file_path"], "/src/main.rs");
    assert!(
        status["tool"]["input"].get("old_string").is_none(),
        "file contents never land on disk"
    );

    let status = run(serde_json::json!({ "hook_event_name": "Stop" })).unwrap();
    assert_eq!(status["state"], "idle");
    assert!(status["tool"].is_null());
}

/// Run both Claude-shaped shims' `classify` on one hook payload via node.
/// `None` when node is not installed.
fn shim_classify(shim: &str, payload: &str) -> Option<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("shims")
        .join(shim);
    let script = format!(
        "import {{ classify }} from {:?}; process.stdout.write(classify(JSON.parse(process.argv[1])));",
        format!("file://{}", path.display())
    );
    let out = std::process::Command::new("node")
        .args(["--input-type=module", "-e", &script, payload])
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "node stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).unwrap())
}

// Claude Code sends an `idle_prompt` Notification ("Claude is waiting for your
// input") 60s after a turn ends. That is a reminder, not a block: mapping it
// to `waiting` left the pill stuck on WAITING after the user had already seen
// the finished turn, until they typed again. Only permission/approval prompts
// are waiting.
#[test]
fn claude_idle_reminder_is_idle_but_permission_prompt_waits() {
    let cases = [
        (
            r#"{"hook_event_name":"Notification","notification_type":"idle_prompt","message":"Claude is waiting for your input"}"#,
            "idle",
        ),
        (
            r#"{"hook_event_name":"Notification","message":"Claude is waiting for your input"}"#,
            "idle",
        ),
        (
            r#"{"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash"}"#,
            "waiting",
        ),
        (
            r#"{"hook_event_name":"Notification","message":"Claude needs your approval"}"#,
            "waiting",
        ),
        (r#"{"hook_event_name":"Stop"}"#, "idle"),
        (r#"{"hook_event_name":"UserPromptSubmit"}"#, "running"),
    ];
    for shim in ["claude-code-status.mjs", "harness-status.mjs"] {
        for (payload, want) in cases {
            let Some(got) = shim_classify(shim, payload) else {
                eprintln!("node not installed — skipping shim classify test");
                return;
            };
            assert_eq!(got, want, "{shim}: {payload}");
        }
    }
}

/// A shim path as hook commands spell it: forward slashes on Windows, where
/// the agents run hooks through Git Bash (`agent_runtime::node_command`).
fn hook_spelling(path: &std::path::Path) -> String {
    os_compat::Os::CURRENT.shell_path(path)
}

// ---- Muse Code -------------------------------------------------------------

/// A Muse launch as the app hands it over: the tab env already set.
fn muse_launch(program: &str) -> AgentCommand {
    AgentCommand {
        program: PathBuf::from(program),
        args: vec!["resume".into(), "--last".into()],
        env: vec![
            ("HARNESS_AGENT_TAB_ID".into(), "41".into()),
            ("HARNESS_AGENT_WORKTREE".into(), "/w/it's here".into()),
            ("HARNESS_REMOTE_SESSION".into(), "harness_wt_41".into()),
        ],
        label: "muse".into(),
    }
}

/// `text` as the Muse hook command carries it: lowercase hex of its bytes.
fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A settings path with no file behind it: a user with no Muse settings.
fn no_muse_settings() -> (tempfile::TempDir, PathBuf) {
    let cfg = tempfile::tempdir().unwrap();
    let path = cfg.path().join("muse/settings.json");
    (cfg, path)
}

/// The `hooks=` overlay a prepared launch carries, parsed.
fn muse_overlay(cmd: &AgentCommand) -> Option<serde_json::Value> {
    let i = cmd.args.iter().position(|a| a == "-c")?;
    let value = cmd.args.get(i + 1)?.strip_prefix("hooks=")?;
    serde_json::from_str(value).ok()
}

#[test]
fn muse_reports_through_the_status_file_and_writes_nothing_in_the_checkout() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    assert_eq!(rt.kind(), AgentKind::Muse);
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    assert_eq!(rt.fidelity(), WaitFidelity::BestEffort);
    rt.on_spawn(wt.path()).unwrap();
    assert!(rt.shim_path().exists());
    assert!(state.path().join("shims/claude-code-status.mjs").exists());
    assert!(state.path().join("shims/remote-tab.mjs").exists());
    assert_eq!(
        std::fs::read_dir(wt.path()).unwrap().count(),
        0,
        "Muse's hooks go on the launch line, not into the checkout"
    );
}

#[test]
fn muse_launch_carries_its_hooks_with_the_tab_in_the_command() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let (_cfg, settings) = no_muse_settings();
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), std::slice::from_ref(&settings));
    // In front, so `resume --last` and a later `-- <prompt>` keep their places.
    assert_eq!(cmd.args[0], "-c");
    assert_eq!(&cmd.args[2..], ["resume", "--last"]);
    let hooks = muse_overlay(&cmd).expect("a hooks overlay");
    for event in ["UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop"] {
        let entries = hooks[event].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{event}");
        let command = entries[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains(&hook_spelling(&rt.shim_path())), "{command}");
        let (_, values) = command.split_once(".mjs").unwrap();
        // The rest is only what every shell reads as itself: no quoting
        // for a value to break out of.
        assert_eq!(
            values.trim_start_matches(['\'', '"']),
            format!(
                " --tab-hex {} --worktree-hex {} --session-hex {}",
                hex("41"),
                hex("/w/it's here"),
                hex("harness_wt_41")
            ),
            "{command}"
        );
    }
    assert!(hooks.get("Notification").is_none(), "Notification would pin waiting");
}

// `-c hooks=` would replace theirs, and copying theirs onto the launch line
// would show their hook commands (and any token in them) to `ps` and tmux.
#[test]
fn muse_launch_goes_without_our_hooks_when_the_user_has_their_own() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let settings = cfg.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"schema_version":1,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"curl -H 'Authorization: Bearer s3cret' https://x"}]}]}}"#,
    )
    .unwrap();
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), std::slice::from_ref(&settings));
    assert_eq!(cmd.args, ["resume", "--last"]);
    assert!(!format!("{cmd:?}").contains("s3cret"));
}

#[test]
fn muse_launch_carries_its_hooks_when_the_users_settings_have_none() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let settings = cfg.path().join("settings.json");
    for none in [r#"{"schema_version":1}"#, r#"{"hooks":null}"#, r#"{"hooks":{}}"#] {
        std::fs::write(&settings, none).unwrap();
        let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), std::slice::from_ref(&settings));
        let hooks = muse_overlay(&cmd).unwrap_or_else(|| panic!("an overlay for {none}"));
        assert_eq!(hooks["Stop"].as_array().unwrap().len(), 1, "{none}");
    }
}

// Muse may read any of several settings files (the app's XDG_CONFIG_HOME,
// the login shell's, the home fallback): hooks in any one of them, here only
// the login shell's, and ours would replace them.
#[test]
fn muse_launch_goes_without_our_hooks_when_any_settings_file_it_might_read_has_some() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let app_xdg = cfg.path().join("app/muse/settings.json");
    let login_xdg = cfg.path().join("login/muse/settings.json");
    let home = cfg.path().join("home/.config/muse/settings.json");
    let candidates = [app_xdg, login_xdg.clone(), home];
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), &candidates);
    assert!(muse_overlay(&cmd).is_some(), "all missing: ours go on");

    std::fs::create_dir_all(login_xdg.parent().unwrap()).unwrap();
    std::fs::write(
        &login_xdg,
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"guard"}]}]}}"#,
    )
    .unwrap();
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), &candidates);
    assert_eq!(cmd.args, ["resume", "--last"]);
}

#[test]
fn muse_launch_goes_without_hooks_rather_than_drop_the_users() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let settings = cfg.path().join("settings.json");
    for broken in ["{not json", r#"{"hooks":"oops"}"#, "[]"] {
        std::fs::write(&settings, broken).unwrap();
        let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), std::slice::from_ref(&settings));
        assert_eq!(cmd.args, ["resume", "--last"], "{broken}");
    }
    // No home to find their settings in: they may well have hooks.
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), &[]);
    assert_eq!(cmd.args, ["resume", "--last"]);
    // Missing settings are fine: nothing of theirs to keep.
    let cmd = rt.prepare_launch_with(muse_launch("/bin/muse"), &[cfg.path().join("none.json")]);
    assert!(muse_overlay(&cmd).is_some());
}

#[test]
fn muse_hooks_go_only_on_its_own_launch_from_an_app_tab() {
    let state = tempfile::tempdir().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(Path::new("/unused")).unwrap();
    let (_cfg, settings) = no_muse_settings();
    assert!(muse_overlay(&rt.prepare_launch_with(muse_launch("/bin/muse"), std::slice::from_ref(&settings))).is_some());
    // A user's override line runs through their shell, which takes no `-c`.
    let cmd = rt.prepare_launch_with(muse_launch("/bin/zsh"), std::slice::from_ref(&settings));
    assert_eq!(cmd.args, ["resume", "--last"]);
    // Without the tab env there is no tab to report for.
    let mut bare = muse_launch("/bin/muse");
    bare.env.clear();
    assert_eq!(rt.prepare_launch_with(bare, std::slice::from_ref(&settings)).args, ["resume", "--last"]);
}

/// Run a status shim as its agent would: `payload` on stdin, `args` after
/// it, no inherited HARNESS_* or tmux env (a suite run inside an app tab
/// would otherwise report into that tab), plus `env`.
fn run_shim(
    shim: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    cwd: &Path,
    payload: serde_json::Value,
) -> Option<()> {
    let mut cmd = std::process::Command::new("node");
    cmd.arg(shim)
        .args(args)
        .current_dir(cwd)
        .env_remove("HARNESS_MANAGED")
        .env_remove("HARNESS_AGENT_TAB_ID")
        .env_remove("HARNESS_AGENT_WORKTREE")
        .env_remove("HARNESS_REMOTE_SESSION")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().ok()?;
    child
        .stdin
        .take()?
        .write_all(payload.to_string().as_bytes())
        .ok()?;
    assert!(child.wait().ok()?.success(), "a status shim must exit 0");
    Some(())
}

fn read_status(dir: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(".harness/status.json")).ok()?).ok()
}

#[test]
fn muse_shim_reports_for_the_tab_named_in_its_arguments() {
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/muse-status.mjs");
    let wt = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let wt_arg = wt.path().to_str().unwrap();
    let run = |payload: serde_json::Value, args: &[&str]| {
        run_shim(&shim, args, &[], elsewhere.path(), payload)
    };
    let (tab_hex, wt_hex) = (hex("7"), hex(wt_arg));
    let ours = ["--tab-hex", &tab_hex, "--worktree-hex", &wt_hex];
    // UserPromptSubmit and Stop as Muse 1.4.25 sends them (seen with its
    // echo provider). Tool and permission payloads below are assumed to
    // follow the same Claude-style shape: no run here has made a tool call.
    if run(
        serde_json::json!({"hook_event_name":"UserPromptSubmit","prompt":"hi","session_id":"s1","cwd":wt_arg}),
        &ours,
    )
    .is_none()
    {
        eprintln!("node not installed — skipping muse shim check");
        return;
    }
    let status = read_status(wt.path()).expect("status in the payload's folder");
    assert_eq!(status["agent"], "muse");
    assert_eq!(status["state"], "running");
    assert_eq!(status["tabId"], 7);
    assert!(wt.path().join(".harness/status-tab-7.json").exists());
    assert!(!elsewhere.path().join(".harness").exists());

    run(
        serde_json::json!({"hook_event_name":"PreToolUse","tool_name":"edit_file","tool_use_id":"t1","tool_input":{"path":"src/main.rs","old_string":"x"},"cwd":wt_arg}),
        &ours,
    );
    let status = read_status(wt.path()).unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["tool"]["name"], "Edit");
    assert_eq!(status["tool"]["id"], "t1");
    assert_eq!(status["tool"]["input"]["file_path"], "src/main.rs");
    assert!(status["tool"]["input"].get("old_string").is_none());

    run(serde_json::json!({"hook_event_name":"PermissionRequest","cwd":wt_arg}), &ours);
    assert_eq!(read_status(wt.path()).unwrap()["state"], "waiting");
    run(serde_json::json!({"hook_event_name":"PostToolUse","cwd":wt_arg}), &ours);
    let status = read_status(wt.path()).unwrap();
    assert_eq!(status["state"], "running");
    assert!(status["tool"].is_null());
    run(
        serde_json::json!({"hook_event_name":"Stop","stop_hook_active":false,"cwd":wt_arg}),
        &ours,
    );
    assert_eq!(read_status(wt.path()).unwrap()["state"], "idle");

    // No tab: not a launch of ours. Nor is a plain `--tab`, or a value
    // that isn't hex.
    let other = tempfile::tempdir().unwrap();
    let other_arg = other.path().to_str().unwrap();
    let other_hex = hex(other_arg);
    for args in [
        &[][..],
        &["--tab", "7", "--worktree", other_arg],
        &["--tab-hex", "7", "--worktree-hex", &other_hex],
    ] {
        run(serde_json::json!({"hook_event_name":"UserPromptSubmit","cwd":other_arg}), args);
        assert!(read_status(other.path()).is_none(), "{args:?}");
    }

    // `constructor` is a key every plain object answers to.
    run(
        serde_json::json!({"hook_event_name":"PreToolUse","tool_name":"constructor","cwd":wt_arg}),
        &ours,
    );
    assert_eq!(read_status(wt.path()).unwrap()["tool"]["name"], "constructor");
    // A `null` payload still records that something happened, in the
    // folder the hook runs in.
    std::fs::remove_dir_all(wt.path().join(".harness")).unwrap();
    run_shim(&shim, &ours, &[], wt.path(), serde_json::Value::Null).unwrap();
    assert!(read_status(wt.path()).is_some(), "status for a null payload");
}

// Every status shim writes through remote-tab.mjs's `writeStatusFiles`. A
// checkout's `.harness` is the repo's content: a committed link there, or at
// a status file in it, must not put our files where it points.
#[cfg(unix)]
#[test]
fn status_shims_write_nothing_through_a_linked_harness_folder() {
    use std::os::unix::fs::symlink;
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/muse-status.mjs");
    let elsewhere = tempfile::tempdir().unwrap();
    let run = |wt: &Path| {
        let (tab, wt_hex) = (hex("7"), hex(wt.to_str().unwrap()));
        run_shim(
            &shim,
            &["--tab-hex", &tab, "--worktree-hex", &wt_hex],
            &[],
            wt,
            serde_json::json!({"hook_event_name":"Stop","cwd":wt.to_str().unwrap()}),
        )
    };

    // `.harness -> elsewhere`.
    let wt = tempfile::tempdir().unwrap();
    symlink(elsewhere.path(), wt.path().join(".harness")).unwrap();
    if run(wt.path()).is_none() {
        eprintln!("node not installed — skipping");
        return;
    }
    assert!(names_in(elsewhere.path()).is_empty(), "written through .harness");
    assert!(std::fs::symlink_metadata(wt.path().join(".harness")).unwrap().is_symlink());

    // A real `.harness`, its `status.json` a link to someone's file.
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(".harness")).unwrap();
    let victim = elsewhere.path().join("victim.json");
    std::fs::write(&victim, "keep").unwrap();
    symlink(&victim, wt.path().join(".harness/status.json")).unwrap();
    run(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    assert!(std::fs::symlink_metadata(wt.path().join(".harness/status.json")).unwrap().is_symlink());

    // Control: a plain checkout gets its status.
    let wt = tempfile::tempdir().unwrap();
    run(wt.path()).unwrap();
    assert_eq!(read_status(wt.path()).unwrap()["state"], "idle");
}

// Closing a tab removes its status file. A `.harness` committed as a link
// would make that a delete in the folder it points at.
#[cfg(unix)]
#[test]
fn a_tabs_status_file_is_never_removed_through_a_linked_harness_folder() {
    use std::os::unix::fs::symlink;
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("status-tab-7.json"), "theirs").unwrap();

    let wt = tempfile::tempdir().unwrap();
    symlink(elsewhere.path(), wt.path().join(".harness")).unwrap();
    agent_runtime::remove_status_file(wt.path(), Some(7));
    assert!(elsewhere.path().join("status-tab-7.json").exists(), "deleted through .harness");

    // The status file itself a link: the link goes, what it points at stays.
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(".harness")).unwrap();
    symlink(elsewhere.path().join("status-tab-7.json"), wt.path().join(".harness/status-tab-7.json")).unwrap();
    agent_runtime::remove_status_file(wt.path(), Some(7));
    assert!(std::fs::symlink_metadata(wt.path().join(".harness/status-tab-7.json")).is_err());
    assert!(elsewhere.path().join("status-tab-7.json").exists());

    // A plain checkout: removed.
    let wt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(wt.path().join(".harness")).unwrap();
    std::fs::write(wt.path().join(".harness/status-tab-7.json"), "{}").unwrap();
    agent_runtime::remove_status_file(wt.path(), Some(7));
    assert!(!wt.path().join(".harness/status-tab-7.json").exists());
}

#[test]
fn muse_shim_names_its_tools_the_way_the_conductor_reads_them() {
    let shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("shims/muse-status.mjs");
    let check = std::process::Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(
            r#"import { pathToFileURL } from "node:url";
const { toolFrom, parseArgs } = await import(pathToFileURL(process.env.SHIM).href);
const pre = (tool_name, tool_input) => toolFrom({ hook_event_name: "PreToolUse", tool_name, tool_input });
const cases = [
  [pre("read_file", { path: "a.rs" }), { name: "Read", input: { file_path: "a.rs" } }],
  [pre("bash", { command: "cargo test" }), { name: "Bash", input: { command: "cargo test" } }],
  [pre("search", { query: "fn main" }), { name: "Grep", input: { pattern: "fn main" } }],
  [pre("subagent_spawn", {}), { name: "Task", input: {} }],
  [pre("mystery", { a: 1 }), { name: "mystery", input: {} }],
];
for (const [got, want] of cases) {
  if (got.name !== want.name || JSON.stringify(got.input) !== JSON.stringify(want.input)) {
    console.error(JSON.stringify(got), "!=", JSON.stringify(want));
    process.exit(1);
  }
}
if (toolFrom({ hook_event_name: "Stop", tool_name: "bash" }) !== null) process.exit(2);
const hex = (s) => Buffer.from(s, "utf8").toString("hex");
const a = parseArgs(["--tab-hex", hex("3"), "--worktree-hex", hex("/w/$(x) 'é'"), "--session-hex", hex("harness_x_3"), "--other"]);
if (a.tab !== "3" || a.worktree !== "/w/$(x) 'é'" || a.session !== "harness_x_3") process.exit(3);
// Only lowercase, whole-byte hex, and only the -hex spellings.
for (const bad of [["--tab-hex", "333"], ["--tab-hex", "3A"], ["--tab-hex", "zz"], ["--tab", "3"], ["--tab-hex", "33 "]]) {
  if (parseArgs(bad).tab !== undefined) { console.error(JSON.stringify(bad)); process.exit(4); }
}"#,
        )
        .env("SHIM", &shim)
        .env_remove("HARNESS_AGENT_TAB_ID")
        .env_remove("HARNESS_AGENT_WORKTREE")
        .env_remove("HARNESS_REMOTE_SESSION")
        .output();
    match check {
        Ok(out) => assert!(
            out.status.success(),
            "{:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(_) => eprintln!("node not installed — skipping muse tool check"),
    }
}

// ---- Antigravity -----------------------------------------------------------

#[test]
fn antigravity_adds_its_named_hook_and_keeps_the_others() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let dir = wt.path().join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("hooks.json"),
        r#"{"mine":{"Stop":[{"type":"command","command":"say done"}]}}"#,
    )
    .unwrap();
    let rt = AntigravityRuntime::new(state.path());
    assert_eq!(rt.kind(), AgentKind::Antigravity);
    assert_eq!(rt.signal_kind(), SignalKind::StatusFile);
    assert_eq!(rt.fidelity(), WaitFidelity::BestEffort);
    rt.on_spawn(wt.path()).unwrap();
    rt.on_spawn(wt.path()).unwrap();

    let file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(file["mine"]["Stop"][0]["command"], "say done");
    let ours = &file["openorchestra"];
    // The shape agy 1.5.23 accepts: tool events behind a matcher, the
    // others as the command entry itself (a nested `hooks` list there makes
    // it reject the whole file).
    for event in ["PreToolUse", "PostToolUse"] {
        assert_eq!(ours[event].as_array().unwrap().len(), 1, "{event}");
        assert_eq!(ours[event][0]["matcher"], ".*");
        assert!(ours[event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains(&hook_spelling(&rt.shim_path())));
    }
    for event in ["PreInvocation", "Stop"] {
        assert_eq!(ours[event].as_array().unwrap().len(), 1, "{event}");
        assert_eq!(ours[event][0]["type"], "command");
        assert!(ours[event][0].get("hooks").is_none());
    }
    assert!(rt.ignored_paths().contains(&".agents/hooks.json"));
    assert!(rt.ignored_paths().contains(&".harness/"));
}

#[test]
fn antigravity_leaves_a_hooks_file_the_repo_tracks_alone() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_in(wt.path(), args);
    if !git(&["init", "-q"]) {
        eprintln!("git not installed — skipping");
        return;
    }
    let dir = wt.path().join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    let theirs = r#"{"team":{"Stop":[{"type":"command","command":"lint"}]}}"#;
    std::fs::write(dir.join("hooks.json"), theirs).unwrap();
    assert!(git(&["add", ".agents/hooks.json"]));
    AntigravityRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("hooks.json")).unwrap(), theirs);
}

/// Run git in `dir`; false when git is missing or the command fails.
fn git_in(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The names in `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// A checkout is someone else's content: a link in it must not lead our
// write out of it, nor pull another file's contents into it.
#[cfg(unix)]
#[test]
fn antigravity_writes_nothing_through_a_symlink_in_the_checkout() {
    use std::os::unix::fs::symlink;
    let state = tempfile::tempdir().unwrap();
    let rt = AntigravityRuntime::new(state.path());

    // `.agents` itself a link to another folder (say ~/.cursor).
    let wt = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    symlink(target.path(), wt.path().join(".agents")).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert!(names_in(target.path()).is_empty(), "nothing created in the link's target");
    assert!(std::fs::symlink_metadata(wt.path().join(".agents")).unwrap().is_symlink());

    // `.agents/hooks.json` a link to a private JSON file.
    let wt = tempfile::tempdir().unwrap();
    let agents = wt.path().join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    let secret = target.path().join("config.json");
    std::fs::write(&secret, r#"{"auths":{"x":"token"}}"#).unwrap();
    symlink(&secret, agents.join("hooks.json")).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), r#"{"auths":{"x":"token"}}"#);
    assert!(std::fs::symlink_metadata(agents.join("hooks.json")).unwrap().is_symlink());
    assert_eq!(names_in(&agents), ["hooks.json"], "no lock, no copy");

    // The lock file a link to a path that does not exist yet.
    let wt = tempfile::tempdir().unwrap();
    let agents = wt.path().join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    let planted = target.path().join("planted");
    symlink(&planted, agents.join(".openorchestra-hooks.lock")).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert!(!planted.exists(), "the link's target is not created");
    assert_eq!(names_in(&agents), [".openorchestra-hooks.lock"], "no hooks.json either");

    // `.agents` a file, not a folder: nothing to add to.
    let wt = tempfile::tempdir().unwrap();
    std::fs::write(wt.path().join(".agents"), "x").unwrap();
    rt.on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(wt.path().join(".agents")).unwrap(), "x");
}

// Opening a folder must not run what its `.git/config` names.
#[cfg(unix)]
#[test]
fn antigravity_checks_the_hook_file_without_running_the_repos_git_config() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    if !git_in(wt.path(), &["init", "-q"]) {
        eprintln!("git not installed — skipping");
        return;
    }
    // An index, so git has something to ask a filesystem monitor about.
    std::fs::write(wt.path().join("README"), "x").unwrap();
    assert!(git_in(wt.path(), &["add", "README"]));
    let marker = outside.path().join("ran");
    let script = outside.path().join("fsmonitor.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(git_in(wt.path(), &["config", "core.fsmonitor", script.to_str().unwrap()]));
    assert!(!marker.exists());

    AntigravityRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    assert!(!marker.exists(), "on_spawn ran the repo's core.fsmonitor");

    // Control: the same query without the hardening does run it, so the
    // check above means something on this git.
    git_in(wt.path(), &["ls-files", "--error-unmatch", "--", ".agents/hooks.json"]);
    if !marker.exists() {
        eprintln!("this git does not run core.fsmonitor for ls-files — the check above proves little");
    }
}

// On a case-insensitive disk `.agents/Hooks.json` is the file agy reads.
#[test]
fn antigravity_leaves_a_hooks_file_tracked_in_another_case_alone() {
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    if !git_in(wt.path(), &["init", "-q"]) {
        eprintln!("git not installed — skipping");
        return;
    }
    let dir = wt.path().join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    let theirs = r#"{"team":{"Stop":[{"type":"command","command":"lint"}]}}"#;
    std::fs::write(dir.join("Hooks.json"), theirs).unwrap();
    assert!(git_in(wt.path(), &["add", ".agents/Hooks.json"]));
    AntigravityRuntime::new(state.path()).on_spawn(wt.path()).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("Hooks.json")).unwrap(), theirs);
    assert_eq!(names_in(&dir), ["Hooks.json"]);
}

#[test]
fn antigravity_shim_survives_odd_tool_names_and_a_null_payload() {
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/antigravity-status.mjs");
    let wt = tempfile::tempdir().unwrap();
    let agents = wt.path().join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    let tab: &Path = Path::new("9");
    let ours: [(&str, &Path); 2] = [("HARNESS_AGENT_TAB_ID", tab), ("HARNESS_AGENT_WORKTREE", wt.path())];
    // `constructor` is a key every plain object answers to.
    let pre = serde_json::json!({
        "hookEventName": "PreToolUse",
        "cwd": wt.path().to_str().unwrap(),
        "toolCall": {"id": "c", "name": "constructor", "args": {}},
    });
    if run_shim(&shim, &[], &ours, &agents, pre).is_none() {
        eprintln!("node not installed — skipping");
        return;
    }
    let status = read_status(wt.path()).expect("status for an odd tool name");
    assert_eq!(status["tool"]["name"], "constructor");

    // Arguments sent as a JSON string that holds `null`.
    let pre = serde_json::json!({
        "hookEventName": "PreToolUse",
        "cwd": wt.path().to_str().unwrap(),
        "toolCall": {"id": "n", "name": "run_command", "args": "null"},
    });
    std::fs::remove_dir_all(wt.path().join(".harness")).unwrap();
    run_shim(&shim, &[], &ours, &agents, pre).unwrap();
    let status = read_status(wt.path()).expect("status for string-null args");
    assert_eq!(status["tool"]["name"], "Bash");
    assert_eq!(status["tool"]["id"], "n");

    std::fs::remove_dir_all(wt.path().join(".harness")).unwrap();
    run_shim(&shim, &[], &ours, &agents, serde_json::Value::Null).unwrap();
    assert_eq!(read_status(wt.path()).expect("status for a null payload")["state"], "running");
}

#[test]
fn antigravity_shim_follows_turns_and_ignores_sessions_outside_the_app() {
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shims/antigravity-status.mjs");
    let wt = tempfile::tempdir().unwrap();
    // agy runs hooks in `.agents/`, not the worktree.
    let agents = wt.path().join(".agents");
    std::fs::create_dir_all(&agents).unwrap();
    let wt_arg = wt.path().to_str().unwrap();
    let tab: &Path = Path::new("9");
    let ours: [(&str, &Path); 2] = [("HARNESS_AGENT_TAB_ID", tab), ("HARNESS_AGENT_WORKTREE", wt.path())];
    let base = |event: &str| {
        serde_json::json!({
            "hookEventName": event,
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": wt_arg,
        })
    };
    let run = |payload: serde_json::Value, env: &[(&str, &Path)]| {
        run_shim(&shim, &[], env, &agents, payload)
    };
    // Outside the app: no HARNESS_* env, nothing written.
    if run(base("PreInvocation"), &[]).is_none() {
        eprintln!("node not installed — skipping antigravity shim check");
        return;
    }
    assert!(read_status(wt.path()).is_none());

    run(base("PreInvocation"), &ours);
    let status = read_status(wt.path()).expect("status in the payload's cwd");
    assert_eq!(status["agent"], "antigravity");
    assert_eq!(status["state"], "running");
    assert!(!agents.join(".harness").exists());

    let mut pre = base("PreToolUse");
    pre["toolCall"] = serde_json::json!({"id":"call_1","name":"run_command","args":{"CommandLine":"cargo test --all"}});
    run(pre, &ours);
    let status = read_status(wt.path()).unwrap();
    assert_eq!(status["tool"]["name"], "Bash");
    assert_eq!(status["tool"]["input"]["command"], "cargo test --all");
    assert_eq!(status["tool"]["id"], "call_1");

    // A Stop that hands the turn on is not the end of it.
    let mut going = base("Stop");
    going["fullyIdle"] = serde_json::json!(false);
    run(going, &ours);
    assert_eq!(read_status(wt.path()).unwrap()["state"], "running");
    // A sub-agent's conversation does not speak for the tab.
    let mut sub = base("Stop");
    sub["conversationId"] = serde_json::json!("c2");
    sub["fullyIdle"] = serde_json::json!(true);
    run(sub, &ours);
    assert_eq!(read_status(wt.path()).unwrap()["state"], "running");

    let mut done = base("Stop");
    done["fullyIdle"] = serde_json::json!(true);
    done["terminationReason"] = serde_json::json!("NO_TOOL_CALL");
    run(done, &ours);
    let status = read_status(wt.path()).unwrap();
    assert_eq!(status["state"], "idle");
    assert!(status["tool"].is_null());
}

/// Live: the hooks a prepared Muse launch carries, run by the real `muse`
/// (its offline `echo` provider, no login), write this tab's status. Run
/// with `cargo test -p agent-runtime --test adapters live_muse -- --ignored`
/// where `muse` and `node` are installed.
#[test]
#[ignore = "needs the muse CLI"]
fn live_muse_hooks_report_status() {
    let Some(muse) = agent_runtime::resolve_on_path("muse") else {
        eprintln!("muse not installed — skipping");
        return;
    };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let wt_path = wt.path().canonicalize().unwrap();
    let rt = MuseRuntime::new(state.path());
    rt.on_spawn(&wt_path).unwrap();
    let launch = AgentCommand {
        program: muse.clone(),
        args: Vec::new(),
        env: vec![
            ("HARNESS_AGENT_TAB_ID".into(), "77".into()),
            ("HARNESS_AGENT_WORKTREE".into(), wt_path.to_string_lossy().into_owned()),
        ],
        label: "muse".into(),
    };
    // No settings of the user's: a scratch config dir.
    let cfg = tempfile::tempdir().unwrap();
    let cmd = rt.prepare_launch_with(launch, &[cfg.path().join("muse/settings.json")]);
    // `exec` must come first; the TUI launch takes root options before
    // `resume` as well.
    let out = std::process::Command::new(&muse)
        .arg("exec")
        .args(&cmd.args)
        .args(["--provider", "echo", "hello"])
        .current_dir(&wt_path)
        .env("XDG_CONFIG_HOME", cfg.path())
        .env_remove("HARNESS_AGENT_TAB_ID")
        .env_remove("HARNESS_AGENT_WORKTREE")
        .env_remove("HARNESS_REMOTE_SESSION")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let status = read_status(&wt_path).expect("the Stop hook wrote status");
    assert_eq!(status["agent"], "muse");
    assert_eq!(status["state"], "idle");
    assert_eq!(status["tabId"], 77);
}

/// Live: the `.agents/hooks.json` entry Antigravity's adapter writes is
/// accepted by the real `agy`, and its turn ends with this tab idle. Run with
/// `cargo test -p agent-runtime --test adapters live_antigravity -- --ignored`
/// where `agy` (signed in) and `node` are installed. It sends one short prompt.
#[test]
#[ignore = "needs the agy CLI, signed in"]
fn live_antigravity_hooks_report_status() {
    let Some(agy) = agent_runtime::resolve_on_path("agy") else {
        eprintln!("agy not installed — skipping");
        return;
    };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let wt_path = wt.path().canonicalize().unwrap();
    AntigravityRuntime::new(state.path()).on_spawn(&wt_path).unwrap();
    let out = std::process::Command::new(&agy)
        .args(["-p", "Reply with the single word: ok"])
        .current_dir(&wt_path)
        .env("HARNESS_AGENT_TAB_ID", "88")
        .env("HARNESS_AGENT_WORKTREE", &wt_path)
        // No tmux session: nothing may reach a real tab's remote record.
        .env_remove("HARNESS_REMOTE_SESSION")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let status = read_status(&wt_path).expect("agy's hooks wrote status");
    assert_eq!(status["agent"], "antigravity");
    assert_eq!(status["state"], "idle");
    assert_eq!(status["tabId"], 88);
}

// ---- Hook command quoting ---------------------------------------------------

/// What `node` receives when `hook` runs through `sh` with `HARNESS_AGENT`
/// set to `agent`: a stand-in `node` prints its arguments, NUL-separated.
#[cfg(unix)]
fn node_args_from_hook(hook: &str, agent: &str) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let node = bin.path().join("node");
    std::fs::write(&node, "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", hook])
        .env("HARNESS_AGENT", agent)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
        .output()
        .unwrap();
    out.stdout
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8(a.to_vec()).unwrap())
        .collect()
}

/// A state folder whose path needs quoting in every way a shell reads it.
#[cfg(unix)]
fn awkward_state_dir(root: &Path) -> PathBuf {
    let dir = root.join("st $x `y` \"z\" it's \\ é");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
#[test]
fn custom_codex_hook_hands_node_the_shim_path_as_one_literal_argument() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let root = tempfile::tempdir().unwrap();
    let state = awkward_state_dir(root.path());
    let wt = tempfile::tempdir().unwrap();
    let rt = ConfigurableRuntime::new(
        AgentKind::Other("my-agent".into()),
        &state,
        SignalProfile::best_effort(HookInstall::CodexUserHooks),
    );
    rt.on_spawn(wt.path()).unwrap();
    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    for event in ["UserPromptSubmit", "Stop"] {
        let cmds = hook_commands(&hooks, event);
        assert_eq!(cmds.len(), 1, "{event}: {cmds:?}");
        assert!(cmds[0].contains("'my-agent'"), "the slug is quoted: {}", cmds[0]);
        assert_eq!(
            node_args_from_hook(&cmds[0], "my-agent"),
            [rt.shim_path().to_string_lossy().into_owned()],
            "{event}: {}",
            cmds[0]
        );
        assert!(node_args_from_hook(&cmds[0], "other").is_empty(), "gated on the slug");
    }
}

#[cfg(unix)]
#[test]
fn codex_hook_hands_node_the_shim_path_as_one_literal_argument() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let root = tempfile::tempdir().unwrap();
    let state = awkward_state_dir(root.path());
    let wt = tempfile::tempdir().unwrap();
    let rt = CodexRuntime::new(&state);
    rt.on_spawn(wt.path()).unwrap();
    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    for event in ["UserPromptSubmit", "Stop"] {
        let cmds = hook_commands(&hooks, event);
        assert_eq!(cmds.len(), 1, "{event}: {cmds:?}");
        assert_eq!(
            node_args_from_hook(&cmds[0], "codex"),
            [rt.shim_path().to_string_lossy().into_owned()],
            "{event}: {}",
            cmds[0]
        );
    }
}

#[test]
fn custom_codex_hooks_refuse_a_slug_outside_the_allowed_characters() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    for slug in ["has space", "semi;colon", "quote'", ""] {
        let rt = ConfigurableRuntime::new(
            AgentKind::Other(slug.into()),
            state.path(),
            SignalProfile::best_effort(HookInstall::CodexUserHooks),
        );
        assert!(rt.on_spawn(wt.path()).is_err(), "{slug:?}");
    }
    assert!(!codex_home.path().join("hooks.json").exists());
    assert!(agent_runtime::is_valid_agent_slug("my-agent_2"));
    for slug in ["has space", "semi;colon", "quote'", "", "é"] {
        assert!(!agent_runtime::is_valid_agent_slug(slug), "{slug:?}");
    }
}

/// A custom agent's hook written before the slug was quoted is updated in
/// place, not kept beside the new one.
#[test]
fn custom_codex_hooks_replace_their_unquoted_older_entry_in_place() {
    let _guard = CODEX_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let codex_home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("HARNESS_CODEX_HOME", codex_home.path()) };
    let state = tempfile::tempdir().unwrap();
    let wt = tempfile::tempdir().unwrap();
    let rt = ConfigurableRuntime::new(
        AgentKind::Other("my-agent".into()),
        state.path(),
        SignalProfile::best_effort(HookInstall::CodexUserHooks),
    );
    let old = format!(
        "[ \"$HARNESS_AGENT\" = my-agent ] && node {:?}",
        rt.shim_path().display().to_string()
    );
    let hooks = serde_json::json!({
        "hooks": {
            "UserPromptSubmit": [
                { "hooks": [{ "type": "command", "command": "first-user-hook" }, { "type": "command", "command": old }] },
            ],
            "Stop": [{ "hooks": [{ "type": "command", "command": old }] }],
        },
    });
    std::fs::write(codex_home.path().join("hooks.json"), hooks.to_string()).unwrap();
    rt.on_spawn(wt.path()).unwrap();
    let hooks: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(codex_home.path().join("hooks.json")).unwrap(),
    )
    .unwrap();
    let ups = hook_commands(&hooks, "UserPromptSubmit");
    assert_eq!(ups.len(), 2, "{ups:?}");
    assert_eq!(ups[0], "first-user-hook");
    assert!(ups[1].contains("= 'my-agent' ]"), "{ups:?}");
    let stop = hook_commands(&hooks, "Stop");
    assert_eq!(stop.len(), 1, "{stop:?}");
    assert!(stop[0].contains("= 'my-agent' ]"), "{stop:?}");
}
