//! `oo` against a stub hub: a tiny HTTP server that answers `/v1/hello`
//! the way the real hub does and returns canned answers for the API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use oo_cli::{run_with_env, Env};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const TOKEN: &str = "oo_test_token";
const TYPED: &str = "the reply will be typed into your terminal";

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

#[derive(Clone, Copy, PartialEq)]
enum Hello {
    /// Answer with the right hash.
    Good,
    /// Answer with a hash of a different nonce (another process on the port).
    WrongHash,
}

struct Stub {
    addr: SocketAddr,
    nonce: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<HashMap<String, (u16, Value)>>>,
    /// How many more requests to each path are read in full and then hung
    /// up on without an answer (a connection lost after sending).
    drops: Arc<Mutex<HashMap<String, usize>>>,
}

impl Stub {
    fn start(hello: Hello) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let nonce = format!("{:064x}", addr.port() as u128 * 7919);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answers: Arc<Mutex<HashMap<String, (u16, Value)>>> = Arc::default();
        let drops: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        {
            let (seen, answers, drops, nonce) =
                (seen.clone(), answers.clone(), drops.clone(), nonce.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    serve_one(stream, hello, &nonce, &seen, &answers, &drops);
                }
            });
        }
        Stub {
            addr,
            nonce,
            seen,
            answers,
            drops,
        }
    }

    /// Hang up on the next `n` requests to `path` once they were read.
    fn drop_next(&self, path: &str, n: usize) {
        self.drops.lock().unwrap().insert(path.to_string(), n);
    }

    fn answer(&self, path: &str, status: u16, body: Value) {
        self.answers
            .lock()
            .unwrap()
            .insert(path.to_string(), (status, body));
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// API calls (everything but hello).
    fn calls(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| !s.path.starts_with("/v1/hello"))
            .collect()
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn serve_one(
    stream: TcpStream,
    hello: Hello,
    nonce: &str,
    seen: &Mutex<Vec<Seen>>,
    answers: &Mutex<HashMap<String, (u16, Value)>>,
    drops: &Mutex<HashMap<String, usize>>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).unwrap();
        if h.trim().is_empty() {
            break;
        }
        let (k, v) = h.split_once(':').unwrap();
        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
    }
    let len: usize = headers
        .get("content-length")
        .map(|v| v.parse().unwrap())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).unwrap();
    let body: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    seen.lock().unwrap().push(Seen {
        method: method.clone(),
        path: path.clone(),
        headers: headers.clone(),
        body,
    });
    if let Some(n) = drops.lock().unwrap().get_mut(&path).filter(|n| **n > 0) {
        *n -= 1;
        // The whole request was read: closing now sends no answer at all.
        return;
    }

    let (status, reply) = if let Some(c) = path.strip_prefix("/v1/hello?c=") {
        let n = match hello {
            Hello::Good => nonce.to_string(),
            Hello::WrongHash => "someone-else".to_string(),
        };
        (
            200,
            json!({ "hash": hex_sha256(format!("{n}{c}").as_bytes()) }),
        )
    } else if headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {TOKEN}")) {
        (
            401,
            json!({"error": "no agent identity (unknown or revoked token)", "code": "unauthorized"}),
        )
    } else {
        answers.lock().unwrap().get(&path).cloned().unwrap_or((
            404,
            json!({"error": format!("no endpoint {path}"), "code": "not_found"}),
        ))
    };
    let body = serde_json::to_vec(&reply).unwrap();
    let mut s = stream;
    let _ = write!(
        s,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(&body);
}

struct Rig {
    _dir: tempfile::TempDir,
    env: Env,
    stub: Stub,
}

fn write_hub_json(dir: &Path, url: &str, pid: u64, nonce: &str) {
    std::fs::write(
        dir.join("hub.json"),
        serde_json::to_vec(&json!({ "url": url, "pid": pid, "nonce": nonce })).unwrap(),
    )
    .unwrap();
}

fn rig_with(hello: Hello) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let stub = Stub::start(hello);
    write_hub_json(
        dir.path(),
        &stub.url(),
        std::process::id() as u64,
        &stub.nonce,
    );
    Rig {
        env: Env {
            oo_dir: Some(dir.path().to_path_buf()),
            token: Some(TOKEN.to_string()),
        },
        _dir: dir,
        stub,
    }
}

fn rig() -> Rig {
    rig_with(Hello::Good)
}

fn oo(env: &Env, args: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let argv = std::iter::once("oo").chain(args.iter().copied());
    let code = run_with_env(argv, env, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn one_object(stdout: &str) -> Value {
    let v: Value = serde_json::from_str(stdout)
        .unwrap_or_else(|e| panic!("stdout is not one JSON value ({e}): {stdout:?}"));
    assert!(v.is_object(), "{stdout}");
    v
}

// ---------------------------------------------------------------- tests

#[test]
fn no_identity_is_exit_5_with_message() {
    // Not started by openOrchestra: no token, no hub folder.
    let (code, out, err) = oo(&Env::default(), &["agents"]);
    assert_eq!(code, 5, "{err}");
    assert!(out.is_empty());
    assert!(err.contains("no agent identity"), "{err}");
    assert!(err.contains("openOrchestra"), "{err}");
    // It names every variable that carries the identity.
    for var in [
        "HARNESS_OO_DIR",
        "HARNESS_OO_TOKEN ",
        "HARNESS_OO_TOKEN_FILE",
    ] {
        assert!(err.contains(var), "{var}: {err}");
    }

    // A token but no folder is no identity either.
    let half = Env {
        oo_dir: None,
        token: Some(TOKEN.into()),
    };
    assert_eq!(oo(&half, &["agents"]).0, 5);

    // Identity, but the app isn't running (no hub.json).
    let dir = tempfile::tempdir().unwrap();
    let env = Env {
        oo_dir: Some(dir.path().to_path_buf()),
        token: Some(TOKEN.into()),
    };
    let (code, _, err) = oo(&env, &["agents"]);
    assert_eq!(code, 5);
    assert!(
        err.contains("openOrchestra isn't running (or isn't the app that started this agent)"),
        "{err}"
    );

    // The hub doesn't know the token (tab closed, task archived): 401 is 5.
    let r = rig();
    let env = Env {
        token: Some("oo_revoked".into()),
        ..r.env.clone()
    };
    let (code, _, err) = oo(&env, &["agents"]);
    assert_eq!(code, 5, "{err}");
    assert!(err.contains("no agent identity"), "{err}");

    // The same, as JSON: one object, still exit 5.
    let (code, out, _) = oo(&Env::default(), &["agents", "--json"]);
    assert_eq!(code, 5);
    assert_eq!(one_object(&out)["code"], "unavailable");
}

#[test]
fn ask_prints_reply_when_answered() {
    let r = rig();
    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "req-1", "state": "answered", "reply": "use the v2 endpoint"}),
    );
    let (code, out, err) = oo(
        &r.env,
        &["ask", "api", "which", "endpoint?", "--timeout", "5"],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "use the v2 endpoint\n");

    let calls = r.stub.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let c = &calls[0];
    assert_eq!((c.method.as_str(), c.path.as_str()), ("POST", "/v1/ask"));
    assert_eq!(
        c.body,
        json!({"to": "api", "text": "which endpoint?", "timeout_min": 5})
    );
    assert_eq!(c.headers["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(c.headers["host"], r.stub.addr.to_string());
    assert!(!c.headers.contains_key("origin"));
    assert_eq!(c.headers["content-type"], "application/json");

    // hello came first, with a fresh 32-byte challenge, and carried no token.
    let seen = r.stub.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].method, "GET");
    let c1 = seen[0]
        .path
        .strip_prefix("/v1/hello?c=")
        .unwrap()
        .to_string();
    assert_eq!(c1.len(), 64);
    assert!(c1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!seen[0].headers.contains_key("authorization"));
    oo(&r.env, &["ask", "api", "again"]);
    let c2 = r.stub.seen()[2].path.clone();
    assert_ne!(c2, seen[0].path, "challenge must be fresh each time");
    // No --timeout: the hub's default applies.
    assert_eq!(
        r.stub.calls()[1].body,
        json!({"to": "api", "text": "again"})
    );
}

#[test]
fn ask_pending_after_wait_is_exit_4_with_id_and_notice() {
    let r = rig();
    // The hub gave up waiting (90 s) with the request still open.
    r.stub
        .answer("/v1/ask", 200, json!({"id": "req-7", "state": "pending"}));
    let (code, out, err) = oo(&r.env, &["ask", "api", "is the parser done?"]);
    assert_eq!(code, 4, "{err}");
    assert!(out.contains("req-7"), "{out}");
    assert!(out.contains(TYPED), "{out}");
    assert!(out.contains("oo wait req-7"), "{out}");

    // Queued (no agent in that repo yet): the hub's notice is shown.
    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "req-8", "state": "queued", "notice": "queued until an agent opens in web"}),
    );
    let (code, out, _) = oo(&r.env, &["ask", "web", "hi"]);
    assert_eq!(code, 4);
    assert!(out.contains("req-8"), "{out}");
    assert!(out.contains("queued until an agent opens in web"), "{out}");
    assert!(out.contains(TYPED), "{out}");

    // Waiting for the user's approval of a spawn is also 4.
    r.stub.answer(
        "/v1/spawn",
        200,
        json!({"id": "req-9", "state": "awaiting_approval"}),
    );
    let (code, out, _) = oo(&r.env, &["spawn", "codex", "write the tests"]);
    assert_eq!(code, 4);
    assert!(out.contains("req-9") && out.contains("approv"), "{out}");

    // Later, oo wait gets the late reply (Focus 5).
    r.stub.answer(
        "/v1/wait",
        200,
        json!({"id": "req-7", "state": "answered", "reply": "yes, merged"}),
    );
    let (code, out, err) = oo(&r.env, &["wait", "req-7"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "yes, merged\n");
    let wait = r.stub.calls().pop().unwrap();
    assert_eq!(wait.path, "/v1/wait");
    assert_eq!(wait.body, json!({"id": "req-7"}));

    // Still nothing: wait is 4 again, with the id.
    r.stub
        .answer("/v1/wait", 200, json!({"id": "req-7", "state": "pending"}));
    let (code, out, _) = oo(&r.env, &["wait", "req-7"]);
    assert_eq!(code, 4);
    assert!(out.contains("req-7") && out.contains(TYPED), "{out}");
}

#[test]
fn refused_is_exit_3() {
    let r = rig();
    r.stub.answer(
        "/v1/spawn",
        403,
        json!({"error": "helpers can't spawn", "code": "refused"}),
    );
    let (code, out, err) = oo(&r.env, &["spawn", "codex", "help me"]);
    assert_eq!(code, 3);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("helpers can't spawn"), "{err}");

    // The user said no: the request ends denied, with the reason.
    r.stub.answer(
        "/v1/spawn",
        200,
        json!({"id": "req-2", "state": "denied", "reason": "the user said no"}),
    );
    let (code, _, err) = oo(&r.env, &["spawn", "codex", "help me"]);
    assert_eq!(code, 3);
    assert!(
        err.contains("req-2") && err.contains("the user said no"),
        "{err}"
    );

    // Spawn options reach the hub.
    let (_, _, _) = oo(
        &r.env,
        &[
            "spawn",
            "claude",
            "review",
            "this",
            "--task",
            "beta",
            "--repo",
            "web",
            "--label",
            "reviewer",
            "--timeout",
            "10",
        ],
    );
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"kind": "claude", "text": "review this", "task": "beta", "repo": "web",
               "label": "reviewer", "timeout_min": 10})
    );
}

#[test]
fn json_output_is_one_object() {
    let r = rig();
    let agents = json!({"agents": [
        {"name": "api", "kind": "claude", "repo": "api", "busy": true, "helper_of": null, "you": true},
        {"name": "web", "kind": "codex", "repo": "web", "busy": false, "helper_of": null, "you": false},
    ]});
    r.stub.answer("/v1/agents", 200, agents.clone());
    let (code, out, _) = oo(&r.env, &["--json", "agents"]);
    assert_eq!(code, 0);
    assert_eq!(one_object(&out), agents);
    // Text mode lists them.
    let (code, out, _) = oo(&r.env, &["agents"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("api") && out.contains("web") && out.contains("(you)"),
        "{out}"
    );

    let tasks = json!({"tasks": [{"name": "Alpha", "slug": "alpha", "repos": ["api", "web"]}]});
    r.stub.answer("/v1/tasks", 200, tasks.clone());
    let (code, out, _) = oo(&r.env, &["tasks", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(one_object(&out), tasks);

    // Pending: one object carrying the id, exit 4.
    r.stub
        .answer("/v1/ask", 200, json!({"id": "req-3", "state": "pending"}));
    let (code, out, _) = oo(&r.env, &["ask", "--json", "web", "hi"]);
    assert_eq!(code, 4);
    assert_eq!(one_object(&out)["id"], "req-3");

    // Errors are one object too, with the exit code they map to.
    r.stub.answer(
        "/v1/reply",
        409,
        json!({"error": "req-3 was already answered", "code": "conflict"}),
    );
    let (code, out, err) = oo(&r.env, &["reply", "--json", "req-3", "ok"]);
    assert_eq!(code, 1);
    let v = one_object(&out);
    assert_eq!(v["code"], "conflict");
    assert_eq!(v["error"], "req-3 was already answered");
    assert!(err.is_empty(), "{err}");
    // A usage error under --json, too.
    let (code, out, _) = oo(&r.env, &["ask", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(one_object(&out)["code"], "usage");

    // reply sends {id, text}.
    r.stub.answer(
        "/v1/reply",
        200,
        json!({"id": "req-4", "state": "answered", "reply": "done"}),
    );
    let (code, out, _) = oo(&r.env, &["reply", "--json", "req-4", "done"]);
    assert_eq!(code, 0);
    assert_eq!(one_object(&out)["state"], "answered");
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"id": "req-4", "text": "done"})
    );
}

#[test]
fn reads_url_from_hub_json() {
    let r = rig();
    r.stub.answer("/v1/tasks", 200, json!({"tasks": []}));
    assert_eq!(oo(&r.env, &["tasks"]).0, 0);
    assert_eq!(r.stub.calls().len(), 1);

    // The app restarted on another port: oo follows hub.json.
    let moved = Stub::start(Hello::Good);
    moved.answer("/v1/tasks", 200, json!({"tasks": []}));
    let dir = r.env.oo_dir.clone().unwrap();
    write_hub_json(&dir, &moved.url(), std::process::id() as u64, &moved.nonce);
    assert_eq!(oo(&r.env, &["tasks"]).0, 0);
    assert_eq!(moved.calls().len(), 1);
    assert_eq!(r.stub.calls().len(), 1);

    // Something else answers on that port (wrong hash): exit 5, and the token
    // is never sent.
    let imposter = Stub::start(Hello::WrongHash);
    write_hub_json(
        &dir,
        &imposter.url(),
        std::process::id() as u64,
        &imposter.nonce,
    );
    let (code, _, err) = oo(&r.env, &["tasks"]);
    assert_eq!(code, 5);
    assert!(
        err.contains("openOrchestra isn't running (or isn't the app that started this agent)"),
        "{err}"
    );
    assert!(imposter.calls().is_empty());
    assert!(imposter
        .seen()
        .iter()
        .all(|s| !s.headers.contains_key("authorization")));

    // A hub.json pointing off this machine is refused before connecting.
    write_hub_json(
        &dir,
        "http://192.0.2.1:80",
        std::process::id() as u64,
        &r.stub.nonce,
    );
    assert_eq!(oo(&r.env, &["tasks"]).0, 5);

    // Nothing listening there any more (the app quit without cleaning up).
    let gone = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    write_hub_json(
        &dir,
        &format!("http://{gone}"),
        std::process::id() as u64,
        &r.stub.nonce,
    );
    assert_eq!(oo(&r.env, &["tasks"]).0, 5);

    // Garbage in hub.json.
    std::fs::write(dir.join("hub.json"), b"not json").unwrap();
    assert_eq!(oo(&r.env, &["tasks"]).0, 5);
}

#[cfg(unix)]
#[test]
fn hub_json_from_a_dead_process_is_exit_5() {
    let r = rig();
    r.stub.answer("/v1/tasks", 200, json!({"tasks": []}));
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id() as u64;
    child.wait().unwrap();
    let dir = r.env.oo_dir.clone().unwrap();
    write_hub_json(&dir, &r.stub.url(), dead, &r.stub.nonce);
    let (code, _, err) = oo(&r.env, &["tasks"]);
    assert_eq!(code, 5, "{err}");
    assert!(
        r.stub.seen().is_empty(),
        "nothing is sent to a dead app's port"
    );
    // pid 0 means "my process group" to kill(2): never treated as alive.
    write_hub_json(&dir, &r.stub.url(), 0, &r.stub.nonce);
    assert_eq!(oo(&r.env, &["tasks"]).0, 5);
    assert!(r.stub.seen().is_empty());
}

#[test]
fn usage_errors_are_exit_2() {
    let r = rig();
    for args in [
        &[][..],
        &["frobnicate"],
        &["--bogus"],
        &["agents", "extra"],
        &["tasks", "--timeout", "5"],
        &["ask"],
        &["ask", "api"],
        &["ask", "api", "   "],
        &["ask", "api", "hi", "--timeout"],
        &["ask", "api", "hi", "--timeout", "0"],
        &["ask", "api", "hi", "--timeout", "soon"],
        &["ask", "api", "hi", "--task", "beta"],
        &["reply", "req-1"],
        &["spawn", "codex"],
        &["spawn", "codex", "x", "--label"],
        &["wait"],
        &["wait", "a", "b"],
        &["wait", "a", "--timeout", "3"],
    ] {
        let (code, out, err) = oo(&r.env, args);
        assert_eq!(code, 2, "{args:?}: {out} {err}");
        assert!(err.contains("oo --help"), "{args:?}: {err}");
    }
    assert!(r.stub.seen().is_empty(), "usage errors never reach the hub");

    // The hub rejecting the request as malformed is also a usage error.
    r.stub.answer(
        "/v1/spawn",
        400,
        json!({"error": "\"no good\" is not an agent kind", "code": "bad_request"}),
    );
    let (code, _, err) = oo(&r.env, &["spawn", "no good", "x"]);
    assert_eq!(code, 2);
    assert!(err.contains("is not an agent kind"), "{err}");

    // Text after `--` may start with dashes.
    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "r", "state": "answered", "reply": "ok"}),
    );
    assert_eq!(oo(&r.env, &["ask", "api", "--", "--force", "it?"]).0, 0);
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"to": "api", "text": "--force it?"})
    );
}

#[test]
fn messages_may_start_with_a_dash() {
    let r = rig();
    r.stub.answer(
        "/v1/reply",
        200,
        json!({"id": "req-1", "state": "answered", "reply": "- done"}),
    );
    let (code, _, err) = oo(&r.env, &["reply", "req-1", "- done"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"id": "req-1", "text": "- done"})
    );
    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "r", "state": "answered", "reply": "0"}),
    );
    let (code, _, err) = oo(&r.env, &["ask", "api", "-1", "or 0?", "--timeout", "2"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"to": "api", "text": "-1 or 0?", "timeout_min": 2})
    );
    // Before the message starts, an unknown dash word is still a mistake.
    assert_eq!(oo(&r.env, &["ask", "--bogus", "api", "hi"]).0, 2);
    assert_eq!(oo(&r.env, &["agents", "--bogus"]).0, 2);
    assert_eq!(oo(&r.env, &["wait", "req-1", "-x"]).0, 2);
}

#[test]
fn help_says_what_each_command_does() {
    let (code, out, _) = oo(&Env::default(), &["--help"]);
    assert_eq!(code, 0);
    for cmd in ["agents", "tasks", "ask", "reply", "spawn", "wait"] {
        assert!(out.contains(&format!("oo {cmd}")), "{cmd}: {out}");
    }
    assert!(out.contains("typed into your terminal"), "{out}");
    assert!(out.contains("approv"), "{out}");
    assert!(out.contains("--json") && out.contains("--timeout"), "{out}");
    assert_eq!(oo(&Env::default(), &["help"]).1, out);

    let (code, spawn, _) = oo(&Env::default(), &["spawn", "--help"]);
    assert_eq!(code, 0);
    for s in [
        "--task",
        "--repo",
        "--label",
        "approv",
        "new tab",
        "typed into your terminal",
    ] {
        assert!(spawn.contains(s), "{s}: {spawn}");
    }
    assert_eq!(oo(&Env::default(), &["help", "spawn"]).1, spawn);
    for cmd in ["agents", "tasks", "ask", "reply", "wait"] {
        let (code, text, _) = oo(&Env::default(), &[cmd, "-h"]);
        assert_eq!(code, 0, "{cmd}");
        assert!(text.contains(&format!("oo {cmd}")), "{cmd}: {text}");
    }
    let (_, ask, _) = oo(&Env::default(), &["ask", "--help"]);
    assert!(ask.contains("typed into your terminal"), "{ask}");
    let (_, reply, _) = oo(&Env::default(), &["reply", "--help"]);
    assert!(reply.contains("[oo] from"), "{reply}");
}

#[test]
fn a_connection_lost_after_sending_is_exit_1_not_not_running() {
    let r = rig();
    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "r", "state": "answered", "reply": "ok"}),
    );
    r.stub.drop_next("/v1/ask", 1);
    let (code, _, err) = oo(&r.env, &["ask", "api", "hi"]);
    assert_eq!(code, 1, "{err}");
    assert!(!err.contains("isn't running"), "{err}");
    assert!(err.contains("may have gone through"), "{err}");
    assert!(err.contains("oo agents"), "{err}");
    // An ask is never sent twice.
    assert_eq!(r.stub.calls().len(), 1);

    r.stub.drop_next("/v1/reply", 1);
    let (code, out, _) = oo(&r.env, &["reply", "--json", "req-1", "done"]);
    assert_eq!(code, 1);
    assert_eq!(one_object(&out)["code"], "connection_lost");
    assert_eq!(r.stub.calls().len(), 2);
}

#[test]
fn read_only_commands_retry_a_lost_connection_once() {
    let r = rig();
    r.stub.answer("/v1/agents", 200, json!({"agents": []}));
    r.stub.drop_next("/v1/agents", 1);
    let (code, _, err) = oo(&r.env, &["agents"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.stub.calls().len(), 2);

    r.stub.answer(
        "/v1/wait",
        200,
        json!({"id": "req-1", "state": "answered", "reply": "yes"}),
    );
    r.stub.drop_next("/v1/wait", 1);
    let (code, out, err) = oo(&r.env, &["wait", "req-1"]);
    assert_eq!((code, out.trim()), (0, "yes"), "{err}");

    // Only once.
    r.stub.answer("/v1/tasks", 200, json!({"tasks": []}));
    r.stub.drop_next("/v1/tasks", 2);
    let before = r.stub.calls().len();
    let (code, out, _) = oo(&r.env, &["--json", "tasks"]);
    assert_eq!(code, 1);
    assert_eq!(one_object(&out)["code"], "connection_lost");
    assert_eq!(r.stub.calls().len(), before + 2);
}

#[test]
fn help_and_json_inside_a_message_are_text() {
    let r = rig();
    r.stub.answer(
        "/v1/reply",
        200,
        json!({"id": "req-1", "state": "answered", "reply": "x"}),
    );
    let (code, out, err) = oo(&r.env, &["reply", "req-1", "see", "-h", "output"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"id": "req-1", "text": "see -h output"})
    );
    let (code, _, _) = oo(&r.env, &["reply", "req-1", "read", "--help", "first"]);
    assert_eq!(code, 0);
    assert_eq!(
        r.stub.calls().pop().unwrap().body["text"],
        "read --help first"
    );

    r.stub.answer(
        "/v1/ask",
        200,
        json!({"id": "r", "state": "answered", "reply": "added"}),
    );
    let (code, out, err) = oo(&r.env, &["ask", "api", "add", "a", "--json", "flag"]);
    assert_eq!(code, 0, "{err}");
    // Plain output, not JSON.
    assert_eq!(out.trim(), "added");
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"to": "api", "text": "add a --json flag"})
    );
    // The value options still work after the message.
    let (code, _, _) = oo(&r.env, &["ask", "api", "hi", "-h", "--timeout", "5"]);
    assert_eq!(code, 0);
    assert_eq!(
        r.stub.calls().pop().unwrap().body,
        json!({"to": "api", "text": "hi -h", "timeout_min": 5})
    );
    // Before the message starts they are still options.
    let (code, out, _) = oo(&r.env, &["ask", "--json", "api", "hi"]);
    assert_eq!(code, 0);
    assert_eq!(one_object(&out)["reply"], "added");
    let (code, out, _) = oo(&r.env, &["ask", "api", "--json", "hi"]);
    assert_eq!(code, 0);
    assert_eq!(one_object(&out)["reply"], "added");
    let calls = r.stub.calls().len();
    let (code, help, _) = oo(&r.env, &["ask", "api", "--help"]);
    assert_eq!(code, 0);
    assert!(help.contains("Usage: oo ask"), "{help}");
    assert_eq!(r.stub.calls().len(), calls, "help sends nothing");
}

#[test]
fn per_command_help_lists_every_exit_code() {
    let (_, ask, _) = oo(&Env::default(), &["ask", "--help"]);
    let codes = ask.split("Exit codes:").nth(1).unwrap();
    for c in ["0 ", "1 ", "2 ", "3 ", "4 ", "5 "] {
        assert!(codes.contains(c), "ask: {c}: {codes}");
    }
    assert!(codes.contains("yourself"), "{codes}");
    assert!(codes.contains("too many"), "{codes}");
    let (_, spawn, _) = oo(&Env::default(), &["spawn", "--help"]);
    let codes = spawn.split("Exit codes:").nth(1).unwrap();
    for c in ["0 ", "1 ", "2 ", "3 ", "4 ", "5 "] {
        assert!(codes.contains(c), "spawn: {c}: {codes}");
    }
}
