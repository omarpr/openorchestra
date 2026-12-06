//! The ready-made Fly scripts, run with a stub `fly` first on `PATH`.
//!
//! The stub logs each call and answers from files in its folder: `status`
//! (`exists`, `missing` or anything else for a network error), `destroy`
//! (`ok`, `notfound` or anything else for a server error), `signed_out`,
//! `create_fail` and `deploy_fail`. Its messages are flyctl's own (seen with
//! flyctl v0.5.27). Its `proxy` reads stdin until it closes, as
//! `--watch-stdin` does.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const NAME: &str = "oo-fix-login-web";

const STUB: &str = r#"#!/bin/sh
d="$STUB_DIR"
echo "$*" >> "$d/log"
case "$1 $2" in
"auth whoami")
    [ -f "$d/signed_out" ] && { echo "Error: no access token available" >&2; exit 1; }
    echo "someone@example.com"; exit 0 ;;
"status -a")
    case "$(cat "$d/status" 2>/dev/null || echo exists)" in
    exists) echo "{\"Name\":\"$3\"}"; exit 0 ;;
    missing) echo "Error: failed to get app: failed to run get_app_compact: Could not find App \"$3\"" >&2; exit 1 ;;
    *) echo "Error: dial tcp: lookup api.fly.io: no such host" >&2; exit 1 ;;
    esac ;;
"apps create")
    [ -f "$d/create_fail" ] && { echo "Error: Name has already been taken" >&2; exit 1; }
    echo exists > "$d/status"; echo "New app created: $3"; exit 0 ;;
"apps destroy")
    case "$(cat "$d/destroy" 2>/dev/null || echo ok)" in
    ok) echo missing > "$d/status"; echo "Destroyed app $3"; exit 0 ;;
    notfound) echo "Error: app not found (Request ID: 01TEST-iad) (Trace ID: 1234)" >&2; exit 1 ;;
    *) echo "Error: something went wrong on our end" >&2; exit 1 ;;
    esac ;;
esac
case "$1" in
deploy) [ -f "$d/deploy_fail" ] && { echo "Error: build failed" >&2; exit 1; }; echo "deployed"; exit 0 ;;
proxy) echo $$ > "$d/proxy.pid"; cat > /dev/null; exit 0 ;;
esac
echo "stub fly: unexpected $*" >&2
exit 2
"#;

struct Env {
    _tmp: tempfile::TempDir,
    stub: PathBuf,
    bin: PathBuf,
    worktree: PathBuf,
    env_dir: PathBuf,
    report: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let stub = tmp.path().join("stub");
    let bin = tmp.path().join("bin");
    let worktree = tmp.path().join("worktree");
    let env_dir = tmp.path().join("env");
    for d in [&stub, &bin, &worktree, &env_dir] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(bin.join("fly"), STUB).unwrap();
    fs::set_permissions(bin.join("fly"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(worktree.join("Dockerfile"), "FROM busybox\n").unwrap();
    fs::write(worktree.join(".dockerignore"), ".git\n").unwrap();
    fs::write(worktree.join("app.txt"), "v1\n").unwrap();
    git(&worktree, &["init", "-q"]);
    git(&worktree, &["add", "-A"]);
    git(&worktree, &["commit", "-qm", "init"]);
    let report = tmp.path().join("report");
    fs::write(&report, "").unwrap();
    Env { _tmp: tmp, stub, bin, worktree, env_dir, report }
}

/// macOS's bash 3.2 where it exists, as the shebang may find it.
fn bash() -> &'static str {
    if Path::new("/bin/bash").exists() {
        "/bin/bash"
    } else {
        "bash"
    }
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("ready-scripts/fly").join(name)
}

impl Env {
    fn command(&self, name: &str) -> Command {
        let mut cmd = Command::new(bash());
        cmd.arg(script(name))
            .current_dir(&self.worktree)
            .env(
                "PATH",
                format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap_or_default()),
            )
            .env("STUB_DIR", &self.stub)
            .env("HARNESS_ENV_NAME", NAME)
            .env("HARNESS_ENV_PORT", "41999")
            .env("HARNESS_ENV_FILE", &self.report)
            .env("HARNESS_ENV_DIR", &self.env_dir)
            .env("HARNESS_WORKTREE", &self.worktree)
            .env("STALE_POLL_SECS", "1")
            .env("FLY_POLL_SECS", "1")
            .env("DESTROY_RETRY_SECS", "0")
            .env("GONE_POLL_SECS", "1")
            .env("GONE_WAIT_SECS", "2")
            .env("LINK_WAIT_SECS", "0")
            .env_remove("FLY_ORG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, name: &str) -> Output {
        self.command(name).output().unwrap()
    }

    fn spawn_start(&self) -> Child {
        self.command("start.sh").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    fn set(&self, file: &str, text: &str) {
        fs::write(self.stub.join(file), text).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(self.stub.join("log")).unwrap_or_default()
    }

    fn report(&self) -> String {
        fs::read_to_string(&self.report).unwrap()
    }

    fn app_name(&self) -> Option<String> {
        fs::read_to_string(self.env_dir.join("app-name")).ok().map(|s| s.trim().to_string())
    }

    fn wait_for(&self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}\nreport:\n{}\nfly log:\n{}",
                self.report(),
                self.log()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_deployed(&self) {
        self.wait_for("the deploy note", || self.report().contains("deployed "));
    }
}

fn is_alive(pid: i32) -> bool {
    Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Exit status of `child` once it ends by itself, within 20 s.
fn wait_exit(child: &mut Child) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if Instant::now() > deadline {
            kill(child);
            panic!("the start script did not end");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn shaped_like_ours(name: &str) -> bool {
    let Some(hex) = name.strip_prefix(&format!("{NAME}-")) else {
        return false;
    };
    hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

// ---- stop ----

#[test]
fn stop_destroys_the_app_confirms_it_is_gone_and_forgets_its_name() {
    for destroy in ["ok", "notfound"] {
        let e = env();
        let app = format!("{NAME}-0a1b2c");
        fs::write(e.env_dir.join("app-name"), format!("{app}\n")).unwrap();
        e.set("destroy", destroy);
        e.set("status", "missing");
        let out = e.run("stop.sh");
        assert!(out.status.success(), "{destroy}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(e.log().contains(&format!("apps destroy {app} --yes")), "{}", e.log());
        assert!(e.report().contains("gone=1"));
        assert_eq!(e.app_name(), None, "app-name is deleted");
    }
}

#[test]
fn stop_reads_the_reported_id_when_there_is_no_saved_name() {
    let e = env();
    let app = format!("{NAME}-ffee00");
    fs::write(&e.report, format!("id={app}\nnote=x\n")).unwrap();
    let out = e.run("stop.sh");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(e.log().contains(&format!("apps destroy {app} --yes")));
}

#[test]
fn stop_that_cannot_reach_fly_fails_and_keeps_the_record_open() {
    let e = env();
    let app = format!("{NAME}-0a1b2c");
    fs::write(e.env_dir.join("app-name"), format!("{app}\n")).unwrap();
    e.set("destroy", "notfound");
    e.set("status", "network");
    let out = e.run("stop.sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(!e.report().contains("gone=1"));
    assert_eq!(e.app_name(), Some(app));
}

#[test]
fn stop_whose_destroy_keeps_failing_fails() {
    let e = env();
    fs::write(e.env_dir.join("app-name"), format!("{NAME}-0a1b2c\n")).unwrap();
    e.set("destroy", "server");
    let out = e.run("stop.sh");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(e.log().matches("apps destroy").count(), 3, "three tries");
    assert!(!e.report().contains("gone=1"));
}

#[test]
fn stop_tries_no_more_past_its_time_budget() {
    let e = env();
    fs::write(e.env_dir.join("app-name"), format!("{NAME}-0a1b2c\n")).unwrap();
    e.set("destroy", "server");
    let out = e.command("stop.sh").env("STOP_BUDGET_SECS", "0").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(e.log().matches("apps destroy").count(), 1, "{}", e.log());
}

#[test]
fn stop_with_nothing_created_does_not_call_fly() {
    let e = env();
    let out = e.run("stop.sh");
    assert!(out.status.success());
    assert_eq!(e.log(), "");
}

#[test]
fn stop_never_destroys_an_app_it_did_not_name() {
    for id in ["prod-api", &format!("{NAME}-xyz123"), &format!("{NAME}-0a1b2"), "oo-other-0a1b2c"] {
        let e = env();
        fs::write(&e.report, format!("id={id}\n")).unwrap();
        fs::write(e.env_dir.join("app-name"), format!("{id}\n")).unwrap();
        let out = e.run("stop.sh");
        assert!(out.status.success(), "{id}");
        assert!(!e.log().contains("apps destroy"), "{id}: {}", e.log());
    }
}

#[test]
fn stop_without_a_working_fly_fails() {
    let e = env();
    fs::write(e.env_dir.join("app-name"), format!("{NAME}-0a1b2c\n")).unwrap();
    e.set("signed_out", "");
    let out = e.run("stop.sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(!e.log().contains("apps destroy"));
}

// ---- start ----

#[test]
fn start_without_a_dockerfile_fails_before_calling_fly() {
    let e = env();
    fs::remove_file(e.worktree.join("Dockerfile")).unwrap();
    let out = e.run("start.sh");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(e.log(), "");
    assert!(e.report().contains("note=no Dockerfile in the worktree"));
    assert!(!e.report().contains("id="));
}

#[test]
fn start_signed_out_fails_before_creating_anything() {
    let e = env();
    e.set("signed_out", "");
    let out = e.run("start.sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(e.report().contains("note=not signed in to Fly: run fly auth login"));
    assert!(!e.log().contains("apps create"));
}

#[test]
fn start_creates_a_missing_app_reports_it_and_deploys_privately() {
    let e = env();
    e.set("status", "missing");
    let mut child = e.spawn_start();
    e.wait_deployed();
    kill(&mut child);

    let app = e.app_name().expect("app-name saved");
    assert!(shaped_like_ours(&app), "{app}");
    let log = e.log();
    let create = log.find(&format!("apps create {app} --org personal")).expect(&log);
    let deploy_line = log.lines().find(|l| l.starts_with("deploy ")).expect(&log);
    assert!(log.find("deploy ").unwrap() > create);
    for flag in ["--no-public-ips", "--flycast", "--ha=false", "--yes", &format!("-a {app}")] {
        assert!(deploy_line.contains(flag), "{flag} in {deploy_line}");
    }
    assert!(!deploy_line.contains("--depot"), "flyctl's default builder: {deploy_line}");
    assert!(deploy_line.contains(&format!("-c {}", e.env_dir.join("fly.toml").display())));
    assert!(deploy_line.contains(&format!("--ignorefile {}", e.env_dir.join("deploy.dockerignore").display())));
    let report = e.report();
    assert!(report.contains(&format!("id={app}\n")), "{report}");
    assert!(report.contains("stale=0"), "{report}");
    assert!(!report.contains("expires="), "{report}");
    let toml = fs::read_to_string(e.env_dir.join("fly.toml")).unwrap();
    assert!(toml.contains(&format!("app = \"{app}\"")), "{toml}");
    assert!(toml.contains("internal_port = 8080"), "{toml}");
    assert!(toml.contains("auto_stop_machines = \"stop\""), "{toml}");
    assert!(toml.contains("min_machines_running = 0"), "{toml}");
    // flyctl joins [build] dockerfile to the config's folder even when it is
    // absolute, and the config lives outside the worktree.
    assert!(!toml.contains("[build]") && !toml.contains("dockerfile"), "{toml}");
    assert!(
        deploy_line.contains(&format!("--dockerfile {}", e.worktree.join("Dockerfile").display())),
        "{deploy_line}"
    );
    let proxy = log.lines().find(|l| l.starts_with("proxy ")).expect(&log);
    assert!(proxy.contains(&format!("41999:80 {app}.flycast -a {app}")), "{proxy}");
    assert!(proxy.contains("--watch-stdin"), "{proxy}");
    assert!(proxy.contains("--bind-addr 127.0.0.1"));
    // The worktree is not touched.
    assert!(!e.worktree.join("fly.toml").exists());
}

#[test]
fn start_reuses_an_existing_app_and_still_reports_it() {
    let e = env();
    let app = format!("{NAME}-a1b2c3");
    fs::write(e.env_dir.join("app-name"), format!("{app}\n")).unwrap();
    e.set("status", "exists");
    let mut child = e.spawn_start();
    e.wait_deployed();
    kill(&mut child);
    assert!(!e.log().contains("apps create"), "{}", e.log());
    assert!(e.report().contains(&format!("id={app}\n")));
}

#[test]
fn start_ignores_an_id_carried_over_from_another_script() {
    let e = env();
    fs::write(&e.report, "id=prod-api\n").unwrap();
    e.set("status", "missing");
    let mut child = e.spawn_start();
    e.wait_deployed();
    kill(&mut child);
    let app = e.app_name().unwrap();
    assert!(shaped_like_ours(&app), "{app}");
    assert!(!e.log().contains("prod-api"), "{}", e.log());
}

#[test]
fn a_failed_create_or_deploy_fails_the_start() {
    let e = env();
    e.set("status", "missing");
    e.set("create_fail", "");
    let out = e.run("start.sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(e.report().contains("note=Error: Name has already been taken"), "{}", e.report());
    assert!(!e.report().contains("id="));
    assert_eq!(e.app_name(), None, "a refused name is forgotten");

    let e = env();
    e.set("deploy_fail", "");
    let out = e.run("start.sh");
    assert_eq!(out.status.code(), Some(1));
    // The app exists, so it is reported and Stop can destroy it.
    assert!(e.report().contains("id="));
    assert!(e.report().contains("note=deploy failed (see output)"));
}

#[test]
fn start_that_cannot_reach_fly_fails_without_creating() {
    let e = env();
    e.set("status", "network");
    let out = e.run("start.sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(e.report().contains("note=cannot reach Fly: Error: dial tcp"), "{}", e.report());
    assert!(!e.log().contains("apps create"));
}

#[test]
fn edits_to_the_code_mark_it_stale_and_harness_files_do_not() {
    let e = env();
    let mut child = e.spawn_start();
    e.wait_deployed();
    fs::create_dir_all(e.worktree.join(".harness")).unwrap();
    fs::write(e.worktree.join(".harness/notes.md"), "agent notes\n").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!e.report().contains("stale=1"), "{}", e.report());

    fs::write(e.worktree.join("app.txt"), "v2\n").unwrap();
    e.wait_for("stale=1", || e.report().contains("stale=1"));
    // Written once, on the change.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(e.report().matches("stale=1").count(), 1, "{}", e.report());

    // An untracked file counts too, once the edit is undone.
    fs::write(e.worktree.join("app.txt"), "v1\n").unwrap();
    e.wait_for("stale=0", || e.report().ends_with("stale=0\n"));
    fs::write(e.worktree.join("new.txt"), "new\n").unwrap();
    e.wait_for("stale=1 again", || e.report().matches("stale=1").count() == 2);
    kill(&mut child);
}

#[test]
fn an_app_destroyed_elsewhere_ends_the_start_as_gone() {
    let e = env();
    let mut child = e.spawn_start();
    e.wait_deployed();
    e.set("status", "missing");
    assert_eq!(wait_exit(&mut child), Some(0));
    assert!(e.report().contains("gone=1"));
    assert!(e.report().contains("note=the Fly app is gone"));
    assert_eq!(e.app_name(), None, "the next Start draws a new name");
}

#[test]
fn an_unreachable_fly_does_not_end_the_start() {
    let e = env();
    let mut child = e.spawn_start();
    e.wait_deployed();
    e.set("status", "network");
    e.wait_for("the cannot reach note", || e.report().contains("note=cannot reach Fly\n"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(child.try_wait().unwrap().is_none(), "still running");
    assert!(!e.report().contains("gone=1"));
    // Back again: the deploy note returns.
    e.set("status", "exists");
    e.wait_for("the deploy note again", || {
        e.report().lines().rev().find(|l| l.starts_with("note=")).is_some_and(|l| l.contains("deployed "))
    });
    kill(&mut child);
}

#[test]
fn the_proxy_ends_with_the_script_even_on_kill_9() {
    let e = env();
    let mut child = e.spawn_start();
    e.wait_deployed();
    let pid_file = e.stub.join("proxy.pid");
    e.wait_for("the proxy", || pid_file.exists());
    let proxy: i32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(is_alive(proxy));
    child.kill().unwrap(); // SIGKILL: no trap runs.
    child.wait().unwrap();
    e.wait_for("the proxy to end", || !is_alive(proxy));
}

#[test]
fn a_proxy_that_ends_is_started_again() {
    let e = env();
    let mut child = e.spawn_start();
    e.wait_deployed();
    let pid_file = e.stub.join("proxy.pid");
    e.wait_for("the proxy", || pid_file.exists());
    let first: i32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    Command::new("kill").arg(first.to_string()).status().unwrap();
    e.wait_for("a second proxy", || {
        fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .is_some_and(|p| p != first && is_alive(p))
    });
    assert!(e.report().contains("note=reconnecting to Fly"));
    kill(&mut child);
}

#[test]
fn the_deployed_note_waits_for_the_link_to_answer() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    // Stands in for the proxy's port: the first connection gets nothing
    // back, as a new Machine's first request did on real Fly; later ones get
    // a page.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { break };
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            if n > 0 {
                let _ = conn.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        }
    });

    let e = env();
    let mut child = e
        .command("start.sh")
        .env("HARNESS_ENV_PORT", port.to_string())
        .env("LINK_WAIT_SECS", "20")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    e.wait_deployed();
    kill(&mut child);
    assert!(seen.load(Ordering::SeqCst) >= 2, "the note came before the link answered");
}

#[test]
fn a_link_that_never_answers_still_gets_the_deployed_note() {
    let e = env();
    let mut child = e
        .command("start.sh")
        .env("HARNESS_ENV_PORT", "1")
        .env("LINK_WAIT_SECS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    e.wait_deployed();
    kill(&mut child);
}

#[test]
fn deploy_appends_fixed_exclusions_with_or_without_project_rules() {
    for project_rules in [Some("build\n!.env"), None] {
        let e = env();
        let path = e.worktree.join(".dockerignore");
        match project_rules {
            Some(rules) => fs::write(path, rules).unwrap(),
            None => fs::remove_file(path).unwrap(),
        }
        e.set("deploy_fail", "");
        let _ = e.run("start.sh");
        let rules = fs::read_to_string(e.env_dir.join("deploy.dockerignore")).unwrap();
        assert!(rules.starts_with(project_rules.unwrap_or("")));
        assert!(rules.ends_with("\n**/.env*\n**/.harness\n**/.git\n**/*.pem\n**/*.key\n"));
        assert!(e.log().contains("--ignorefile "));
    }
    let start = fs::read_to_string(script("start.sh")).unwrap();
    for flag in ["core.fsmonitor=false", "core.hooksPath=/dev/null", "--no-textconv", "--no-ext-diff", "--no-filters"] {
        assert!(start.contains(flag));
    }
}
