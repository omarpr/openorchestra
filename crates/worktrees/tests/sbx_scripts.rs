//! The ready-made sbx start and stop scripts, run against stub `sbx`, `ssh`,
//! `rsync` and `docker` on a temporary PATH. The "sandbox" is a folder: what
//! the scripts run inside it over SSH runs locally with HOME set to it.
//!
//! The real service is not used here (see the spec's Validation).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use worktrees::SBX;

const STUB_SBX: &str = r#"#!/bin/bash
S="$OO_STUB"
args=()
for a in "$@"; do case "$a" in --no-input|--cloud) ;; *) args+=("$a") ;; esac; done
printf '%s\n' "$*" >> "$S/calls"
state() { cat "$S/state" 2>/dev/null || echo running; }
case "${args[0]}" in
ls)
  [ -f "$S/ls.fail" ] && { echo "error: not signed in to Docker" >&2; echo "  try: sbx login" >&2; exit 1; }
  cat "$S/ls.json" 2>/dev/null || echo '[]' ;;
create)
  echo "mode-at-create=$(cat "$HARNESS_ENV_DIR/sbx-mode" 2>/dev/null) ids-before=$(cat "$HARNESS_ENV_FILE" 2>/dev/null | grep -c '^id=')" >> "$S/events"
  [ -f "$S/create.breaks-ls" ] && touch "$S/ls.fail"
  [ -f "$S/ls.after-create" ] && mv -f "$S/ls.after-create" "$S/ls.json"
  [ -f "$S/create.fail" ] && { echo "error: create broke" >&2; exit 1; }
  echo running > "$S/state"
  echo "warning: could not fetch cloud secrets" >&2
  echo "Created sandbox ${STUB_ID:-sbx_test123}" ;;
ttl)
  id="${args[2]}"
  [ -f "$S/ttl.deaf" ] && { echo "Error: sandbox '$id' not found" >&2; trap '' TERM; exec sleep 62; }
  case "$(state)" in
  running) printf '{"id":"%s","expires_at":"2030-01-01T00:00:00Z","max_remaining_seconds":3600,"stopped":false}\n' "$id" ;;
  stopped) printf '{"id":"%s","expires_at":"","max_remaining_seconds":3000,"stopped":true}\n' "$id" ;;
  gone) echo "Error: sandbox '$id' not found" >&2; echo "  try: sbx --cloud ls" >&2; exit 1 ;;
  *) echo "error: dial tcp: i/o timeout" >&2; exit 1 ;;
  esac ;;
inspect)
  id="${args[1]}"
  case "$(state)" in
  running) printf '{"name":"%s","status":"running"}\n' "$id" ;;
  stopped) printf '{"name":"%s","status":"stopped"}\n' "$id" ;;
  gone) echo "error: sandbox '$id' not found" >&2; exit 1 ;;
  *) echo "error: daemon not answering" >&2; exit 1 ;;
  esac ;;
rm)
  [ -f "$S/rm.deaf" ] && { trap '' TERM; exec sleep 61; }
  [ -f "$S/rm.fail" ] && { echo "error: sandbox is busy" >&2; exit 1; }
  [ -f "$S/rm.keeps" ] || echo gone > "$S/state"
  exit 0 ;;
secret)
  if [ "${args[1]}" = set-custom ]; then
    if [ -f "$S/set-custom.fail-once" ]; then
      rm -f "$S/set-custom.fail-once"
      echo "error: Cloud sandboxes require a Docker Agentic Platform subscription" >&2
      exit 1
    fi
    n=$(ls "$S" | grep -c '^secret-stdin')
    cat > "$S/secret-stdin.$n"
  fi
  [ "${args[1]}" = rm ] && [ -f "$S/secret-rm.slow" ] && [[ " $* " = *cf-api-token* ]] && sleep 4
  if [ "${args[1]}" = rm ] && [ -f "$S/secret-rm.fail" ]; then echo "error: secret store down" >&2; exit 1; fi
  exit 0 ;;
exec)
  mkdir -p "$S/remote-home"
  HOME="$S/remote-home" exec bash -s ;;
*) echo "stub sbx: unknown $*" >&2; exit 2 ;;
esac
"#;

const STUB_SSH: &str = r#"#!/bin/bash
S="$OO_STUB"
printf '%s\n' "$*" >> "$S/ssh.calls"
case " $* " in
*" -O check "*) [ -f "$S/master.pid" ] && kill -0 "$(cat "$S/master.pid")" 2>/dev/null && exit 0; exit 255 ;;
*" -O exit "*) p=$(cat "$S/master.pid" 2>/dev/null); [ -n "$p" ] && kill "$p" 2>/dev/null; rm -f "$S/master.pid"; exit 0 ;;
*" -M "*)
  [ -f "$S/ssh.fail" ] && { echo "ssh: dial gateway: i/o timeout" >&2; exit 255; }
  echo $$ > "$S/master.pid"
  trap 'rm -f "$S/master.pid"; exit 0' TERM HUP INT
  while :; do sleep 0.1; done ;;
esac
mkdir -p "$S/remote-home"
cd "$S/remote-home" || exit 255
HOME="$S/remote-home" exec bash -c "${@: -1}"
"#;

const STUB_RSYNC: &str = r#"#!/bin/bash
S="$OO_STUB"
# The receiving side the real rsync starts from PATH.
[ "$1" = --server ] && exec "$OO_REAL_RSYNC" "$@"
printf '%s\n' "$*" >> "$S/rsync.calls"
[ -f "$S/rsync.fail" ] && { echo "rsync: connection unexpectedly closed" >&2; exit 12; }
# An rsync still running from an earlier call: two would write at once.
for h in $(cat "$S/rsync.hung" "$S/rsync.kid" 2>/dev/null); do
  st=$(ps -o stat= -p "$h" 2>/dev/null)
  [ -n "$st" ] && [ "${st#Z}" = "$st" ] && echo "$h" >> "$S/rsync.overlap"
done
[ -f "$S/rsync.hang" ] && { echo $$ >> "$S/rsync.hung"; exec sleep 60; }
# Once: hang and ignore TERM, so only KILL ends it.
[ -f "$S/rsync.deaf" ] && { rm -f "$S/rsync.deaf"; echo $$ >> "$S/rsync.hung"; trap '' TERM; exec sleep 63; }
# Once: hang with a child of its own (as rsync's ssh) that ignores TERM.
if [ -f "$S/rsync.deaf-kid" ]; then
  rm -f "$S/rsync.deaf-kid"
  echo $$ >> "$S/rsync.hung"
  ( trap '' TERM; exec sleep 64 ) &
  echo $! >> "$S/rsync.kid"
  exec sleep 65
fi
# The script's own flags, without -e and with host:dest made a local path.
flags=()
while [ $# -gt 2 ]; do
  case "$1" in -e) shift 2; continue ;; esac
  flags+=("$1"); shift
done
src="$1"
dest="$S/remote-home/${2#*:}"
mkdir -p "$dest"
[ -n "$OO_REAL_RSYNC" ] && exec "$OO_REAL_RSYNC" "${flags[@]}" "$src" "$dest"
exit 0
"#;

const STUB_DOCKER: &str = r#"#!/bin/bash
printf '%s\n' "$*" >> "$OO_STUB/docker.calls"
echo "compose is up"
exec sleep 5
"#;

/// Like a remote sandbox, the project outlives the start that launched it.
const STUB_SETSID: &str = r#"#!/bin/bash
exec perl -e 'use POSIX; POSIX::setsid(); exec @ARGV or die "exec: $!"' -- "$@"
"#;

struct Env {
    _tmp: tempfile::TempDir,
    wt: PathBuf,
    stub: PathBuf,
    state: PathBuf,
    report: PathBuf,
    start: PathBuf,
    stop: PathBuf,
    out: PathBuf,
    port: u16,
}

fn write_exe(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(wt: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(wt)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn real_rsync() -> Option<String> {
    ["/usr/bin/rsync", "/bin/rsync"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .map(str::to_string)
}

/// A worktree (a git repo with an ignored file and folder), the stubs, and
/// the start script with `settings` replacing its defaults (`APP_PORT=8080`
/// and a RUN_CMD that stays up unless given).
fn env(settings: &[(&str, &str)]) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let wt = root.join("wt");
    let stub = root.join("stub");
    let bin = stub.join("bin");
    let state = root.join("env").join("state");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&state).unwrap();
    write_exe(&bin.join("sbx"), STUB_SBX);
    write_exe(&bin.join("ssh"), STUB_SSH);
    write_exe(&bin.join("rsync"), STUB_RSYNC);
    write_exe(&bin.join("docker"), STUB_DOCKER);
    write_exe(&bin.join("setsid"), STUB_SETSID);
    git(&wt, &["init", "-q"]);
    fs::write(wt.join(".gitignore"), "ignored.txt\nnode_modules/\n.env.local\ndist/\n").unwrap();
    fs::write(wt.join("app.txt"), "v1\n").unwrap();
    fs::write(wt.join("ignored.txt"), "local only\n").unwrap();
    fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
    fs::write(wt.join("node_modules/pkg/index.js"), "x\n").unwrap();

    let mut start = SBX.start.to_string();
    let mut settings: Vec<(String, String)> = settings
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if !settings.iter().any(|(k, _)| k == "APP_PORT") {
        settings.push(("APP_PORT".into(), "8080".into()));
    }
    if !settings.iter().any(|(k, _)| k == "RUN_CMD") {
        settings.push(("RUN_CMD".into(), "'echo project-up; sleep 20'".into()));
    }
    for (key, value) in &settings {
        let line = start
            .lines()
            .find(|l| l.starts_with(&format!("{key}=")))
            .unwrap_or_else(|| panic!("no {key}= line"))
            .to_string();
        start = start.replacen(&line, &format!("{key}={value}"), 1);
    }
    let start_path = root.join("start.sh");
    let stop_path = root.join("stop.sh");
    write_exe(&start_path, &start);
    write_exe(&stop_path, SBX.stop);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Env {
        wt,
        report: root.join("env").join("report"),
        out: root.join("out.txt"),
        start: start_path,
        stop: stop_path,
        stub,
        state,
        port,
        _tmp: tmp,
    }
}

/// Parallel tests write freshly created scripts while sibling threads `fork`
/// for `Command::spawn`; on Linux a forked child can momentarily inherit a
/// writable fd until its own `execve` closes `O_CLOEXEC` fds, causing
/// `ETXTBSY` ("Text file busy") when executing the script.
fn spawn_retry(cmd: &mut Command) -> Child {
    for _ in 0..50 {
        match cmd.spawn() {
            Ok(child) => return child,
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("spawn failed: {err}"),
        }
    }
    cmd.spawn().unwrap()
}

impl Env {
    fn command(&self, script: &Path, extra: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(script);
        cmd.current_dir(&self.wt)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.stub.join("bin").display()))
            .env("HOME", self.stub.join("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("OO_STUB", &self.stub)
            .env("OO_REAL_RSYNC", real_rsync().unwrap_or_default())
            .env("HARNESS_WORKTREE", &self.wt)
            .env("HARNESS_ENV_NAME", "oo-t-web")
            .env("HARNESS_ENV_PORT", self.port.to_string())
            .env("HARNESS_ENV_FILE", &self.report)
            .env("HARNESS_ENV_DIR", &self.state)
            .env("OO_SBX_POLL", "1")
            .env("OO_SBX_TICK", "0.2")
            .env("OO_SBX_STALE_AFTER", "1")
            .env("OO_SBX_BACKOFF_MAX", "1")
            .env("OO_SBX_CONNECT_WAIT", "3")
            .env("OO_SBX_STOP_BUDGET", "10")
            .env("OO_SBX_STOP_RETRY", "1")
            .env("OO_SBX_STOP_POLL", "1");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    /// Start in the background, in its own process group like a tab.
    fn spawn_start(&self, extra: &[(&str, &str)]) -> Child {
        let out = fs::File::create(&self.out).unwrap();
        let mut cmd = self.command(&self.start, extra);
        cmd.stdout(out.try_clone().unwrap())
            .stderr(out)
            .process_group(0);
        spawn_retry(&mut cmd)
    }

    /// Run a script to the end: (exit code, output).
    fn run(&self, script: &Path, extra: &[(&str, &str)]) -> (i32, String) {
        let mut cmd = self.command(script, extra);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = spawn_retry(&mut cmd).wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    fn report(&self) -> String {
        fs::read_to_string(&self.report).unwrap_or_default()
    }
    fn stub_file(&self, name: &str) -> String {
        fs::read_to_string(self.stub.join(name)).unwrap_or_default()
    }
    fn set(&self, name: &str, body: &str) {
        fs::write(self.stub.join(name), body).unwrap();
    }
    fn output(&self) -> String {
        fs::read_to_string(&self.out).unwrap_or_default()
    }
    fn remote(&self, rel: &str) -> PathBuf {
        self.stub.join("remote-home").join(rel)
    }
    fn created(&self) -> bool {
        self.stub_file("calls").lines().any(|l| l.contains(" create "))
    }
}

fn wait_for(secs: u64, mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    cond()
}

fn wait_exit(child: &mut Child, secs: u64) -> Option<i32> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status.code().unwrap_or(128));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// End a start like closing its tab (HUP to its group), and whatever it
/// left running in the fake sandbox.
fn end(env: &Env, child: &mut Child) {
    let group = format!("-{}", child.id());
    let _ = Command::new("kill").args(["-HUP", "--", &group]).status();
    if wait_exit(child, 5).is_none() {
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
        let _ = child.wait();
    }
    if let Ok(pid) = fs::read_to_string(env.remote(".oo-env/run.pid")) {
        let pid = pid.trim();
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).output();
        let _ = Command::new("kill").args(["-KILL", pid]).output();
    }
}

fn running(env: &Env, child: &mut Child) {
    let up = wait_for(15, || env.output().lines().any(|l| l.starts_with("project-up")));
    if !up {
        end(env, child);
        panic!("start never ran the project:\n{}\nreport:\n{}", env.output(), env.report());
    }
}

// ---- stop -------------------------------------------------------------------

#[test]
fn stop_removes_then_reports_gone_once_not_found() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
    let calls = env.stub_file("calls");
    let lines: Vec<&str> = calls.lines().collect();
    let rm = lines.iter().position(|l| l.contains("rm --force sbx_test123")).expect("rm");
    let ttl = lines.iter().rposition(|l| l.contains("ttl --json sbx_test123")).expect("ttl");
    assert!(rm < ttl, "{calls}");
}

#[test]
fn stop_gives_up_without_gone_while_the_sandbox_is_still_there() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.set("rm.keeps", "");
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "2")]);
    assert_ne!(code, 0, "{out}");
    assert!(!env.report().contains("gone=1"), "{}", env.report());
    assert!(out.contains("still there"), "{out}");
}

#[test]
fn stop_never_reports_gone_when_the_state_cannot_be_read() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.set("state", "error");
    env.set("rm.fail", "");
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "3")]);
    assert_ne!(code, 0, "{out}");
    assert!(!env.report().contains("gone=1"), "{}", env.report());
}

// A provider call that ignores TERM at the deadline is killed: Stop still
// ends within its budget and the app's grace, without gone=1.
#[test]
fn stop_kills_a_call_that_ignores_term_past_its_budget() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.set("rm.deaf", "");
    let started = Instant::now();
    let mut child = env
        .command(&env.stop, &[("OO_SBX_STOP_BUDGET", "0")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let code = wait_exit(&mut child, 40);
    let _ = Command::new("pkill").args(["-KILL", "-f", "sleep 61"]).output();
    assert!(code.is_some_and(|c| c != 0), "{code:?} after {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    assert!(!env.report().contains("gone=1"), "{}", env.report());
}

// A check cut off at the deadline proves nothing, even when it printed
// "not found" before it hung.
#[test]
fn stop_never_reports_gone_from_a_timed_out_check() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.set("ttl.deaf", "");
    let mut child = env
        .command(&env.stop, &[("OO_SBX_STOP_BUDGET", "0")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let code = wait_exit(&mut child, 40);
    let _ = Command::new("pkill").args(["-KILL", "-f", "sleep 62"]).output();
    assert!(code.is_some_and(|c| c != 0), "{code:?}");
    assert!(!env.report().contains("gone=1"), "{}", env.report());
}

impl Env {
    /// What start records before it stores or creates anything.
    fn started_once(&self) {
        fs::write(self.state.join("sbx-mode"), "cloud\n").unwrap();
    }
}

#[test]
fn stop_with_no_id_and_no_sandbox_of_that_name_is_gone() {
    let env = env(&[]);
    env.started_once();
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(env.report(), "id=\ngone=1\n");
    assert!(env.stub_file("calls").contains("ls --json"), "looked by name");
    assert!(!env.stub_file("calls").contains(" rm "), "nothing to remove");
}

#[test]
fn stop_with_no_id_finds_the_sandbox_by_name() {
    let env = env(&[]);
    env.started_once();
    env.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-web","status":"running"}]"#);
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.stub_file("calls").contains("rm --force sbx_orphan1"));
    assert!(env.report().ends_with("gone=1\n"));
}

#[test]
fn stop_with_no_id_and_a_failing_list_exits_without_gone() {
    let env = env(&[]);
    env.started_once();
    env.set("ls.fail", "");
    let (code, out) = env.run(&env.stop, &[]);
    assert_ne!(code, 0, "{out}");
    assert!(!env.report().contains("gone=1"));
}

// A list cut off mid-way (exit 0) finds no sandbox, but proves nothing.
#[test]
fn stop_with_no_id_and_an_unreadable_list_exits_without_gone() {
    let env = env(&[]);
    env.started_once();
    env.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-"#);
    let (code, out) = env.run(&env.stop, &[]);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("could not read the list of sandboxes"), "{out}");
    assert!(!env.report().contains("gone=1"), "{}", env.report());
    assert!(env.state.join("sbx-mode").is_file(), "the mode stays");
}

// null or no output at all still means no sandboxes (only [] was seen on
// the real service, in cloud mode).
#[test]
fn an_empty_list_in_any_form_means_none() {
    for list in ["null", "", " [ ]\n"] {
        let stopping = env(&[]);
        stopping.started_once();
        stopping.set("ls.json", list);
        let (code, out) = stopping.run(&stopping.stop, &[]);
        assert_eq!(code, 0, "{list:?}: {out}");
        assert_eq!(stopping.report(), "id=\ngone=1\n", "{list:?}");
        let starting = env(&[]);
        starting.set("ls.json", list);
        let mut child = starting.spawn_start(&[]);
        running(&starting, &mut child);
        end(&starting, &mut child);
        assert!(starting.created(), "{list:?}");
    }
}

// Without jq a shell match cannot check JSON: only an empty list proves no
// sandbox is left; any other list without the name leaves Stop unsure.
#[test]
fn stop_without_jq_takes_only_an_empty_list_as_none() {
    let no_jq = [("OO_SBX_NO_JQ", "1")];
    for list in [r#"[{"id":"sbx_orphan1","name":}]"#, r#"[{"id":"sbx_other","name":"oo-t-api"}]"#] {
        let unsure = env(&[]);
        unsure.started_once();
        unsure.set("ls.json", list);
        let (code, out) = unsure.run(&unsure.stop, &no_jq);
        assert_eq!(code, 1, "{list}: {out}");
        assert!(out.contains("install jq, then Stop again"), "{out}");
        assert!(!unsure.report().contains("gone=1"), "{list}");
        assert!(unsure.state.join("sbx-mode").is_file());
    }
    let empty = env(&[]);
    empty.started_once();
    empty.set("ls.json", "[]");
    let (code, out) = empty.run(&empty.stop, &no_jq);
    assert_eq!(code, 0, "{out}");
    assert_eq!(empty.report(), "id=\ngone=1\n");
    // Its own name is still found without jq.
    let named = env(&[]);
    named.started_once();
    named.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-web","status":"running"}]"#);
    let (code, out) = named.run(&named.stop, &no_jq);
    assert_eq!(code, 0, "{out}");
    assert!(named.stub_file("calls").contains("rm --force sbx_orphan1"));
}

// Without jq, a list Start cannot read for its name may still hold a
// sandbox left under it: Start makes none, and removes no secrets.
#[test]
fn start_without_jq_makes_nothing_from_a_list_it_cannot_read() {
    let unsure = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    fs::write(unsure.state.join("sbx-secrets"), "oo-t-web-cf-api-token api.cloudflare.com sbx-oo-1\n").unwrap();
    unsure.set("ls.json", r#"[{"id":"sbx_orphan1","name":}]"#);
    let (code, out) = unsure.run(&unsure.start, &[("CF_API_TOKEN", VALUE), ("OO_SBX_NO_JQ", "1")]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("install jq, then Start again"), "{out}");
    let calls = unsure.stub_file("calls");
    assert!(!calls.contains("create") && !calls.contains("secret"), "{calls}");
    assert!(unsure.state.join("sbx-secrets").is_file());
    // An empty list still lets it start.
    let fresh = env(&[]);
    fresh.set("ls.json", "[]");
    let mut child = fresh.spawn_start(&[("OO_SBX_NO_JQ", "1")]);
    running(&fresh, &mut child);
    end(&fresh, &mut child);
    assert!(fresh.stub_file("calls").contains("create"), "{}", fresh.output());
}

// After a failed create, a malformed list read without jq does not prove
// no sandbox was made: the secrets stay for Stop.
#[test]
fn an_unconfirmed_create_without_jq_keeps_the_secrets() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    env.set("create.fail", "");
    env.set("ls.after-create", r#"[{"id":"sbx_x","name":}]"#);
    let (code, out) = env.run(&env.start, &[("CF_API_TOKEN", VALUE), ("OO_SBX_NO_JQ", "1")]);
    assert_eq!(code, 1, "{out}");
    assert!(!env.stub_file("calls").contains("secret rm"), "{}", env.stub_file("calls"));
    assert!(env.state.join("sbx-secrets").is_file());
}

#[test]
fn start_with_an_unreadable_list_creates_nothing() {
    let env = env(&[]);
    env.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-"#);
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(!env.created(), "{out}");
    assert!(env.report().contains("note=sbx ls gave a list that could not be read"), "{}", env.report());
}

// Start failed before it made anything (sbx missing or signed out): Stop
// must not leave the environment Left running for a sandbox never made.
#[test]
fn stop_after_a_start_that_made_nothing_is_gone_without_sbx() {
    let env = env(&[]);
    fs::remove_file(env.stub.join("bin/sbx")).unwrap();
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(env.report(), "id=\ngone=1\n");
    assert!(out.contains("nothing to remove"), "{out}");
}

#[test]
fn stop_after_a_start_that_made_nothing_is_gone_when_signed_out() {
    let env = env(&[]);
    env.set("ls.fail", "");
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(env.report(), "id=\ngone=1\n");
    assert_eq!(env.stub_file("calls"), "", "sbx is not called");
}

// The app carries the last id= into the next launch and keeps
// HARNESS_ENV_DIR. After an environment went, a later Start that fails
// before making anything must still leave Stop nothing to do.
#[test]
fn stop_after_a_later_start_that_made_nothing_is_gone() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.started_once();
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    let last_id = env.report().lines().filter_map(|l| l.strip_prefix("id=")).next_back().map(str::to_string);
    assert_eq!(last_id.as_deref(), Some(""), "the id is cleared: {}", env.report());
    assert!(!env.state.join("sbx-mode").exists(), "the mode is forgotten");
    // The next launch: the carried report has no id, and start fails at ls.
    fs::write(&env.report, "").unwrap();
    env.set("ls.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
}

// A cloud start killed between create and id= leaves only the mode to say
// where its sandbox is. A local start then must not take that over, or Stop
// would look locally and miss the cloud sandbox.
#[test]
fn a_mode_change_with_no_id_yet_is_refused_until_stop_cleans_up() {
    let env = env(&[("SBX_CLOUD", "0")]);
    env.started_once();
    env.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-web","status":"running"}]"#);
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(
        env.report(),
        "note=SBX_CLOUD changed since the last Start; Stop (it cleans up in cloud mode), then Start\n"
    );
    assert!(!env.created());
    assert_eq!(fs::read_to_string(env.state.join("sbx-mode")).unwrap(), "cloud\n");
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.stub_file("calls").contains("rm --force sbx_orphan1"), "stop looked in the cloud");
    assert!(!env.state.join("sbx-mode").exists());
}

fn stop_with_secrets(env: &Env) {
    fs::write(&env.report, "id=sbx_test123\n").unwrap();
    env.started_once();
    fs::write(
        env.state.join("sbx-secrets"),
        "oo-t-web-cf-api-token api.cloudflare.com sbx-oo-aa\noo-t-web-gh-token api.github.com sbx-oo-bb\n",
    )
    .unwrap();
}

#[test]
fn stop_removes_each_secret_scoped_to_the_sandbox_once_it_is_gone() {
    let env = env(&[]);
    stop_with_secrets(&env);
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.report().ends_with("gone=1\n"));
    let calls = env.stub_file("calls");
    let rms: Vec<&str> = calls.lines().filter(|l| l.contains("secret rm")).collect();
    assert_eq!(
        rms,
        [
            "--no-input --cloud secret rm --sandbox oo-t-web oo-t-web-cf-api-token -f",
            "--no-input --cloud secret rm --sandbox oo-t-web oo-t-web-gh-token -f"
        ]
    );
    let rm = calls.find("rm --force sbx_test123").expect("rm");
    assert!(rm < calls.find("secret rm").unwrap(), "{calls}");
    assert!(!env.state.join("sbx-secrets").exists(), "record goes once all are removed");
}

// One removal used up the budget: the next is not started, stays on
// record, and gone=1 is still reported.
#[test]
fn stop_out_of_time_keeps_the_secrets_it_did_not_start_on() {
    let env = env(&[]);
    stop_with_secrets(&env);
    env.set("secret-rm.slow", "");
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "3")]);
    assert_eq!(code, 0, "{out}");
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
    let calls = env.stub_file("calls");
    assert_eq!(calls.matches("secret rm").count(), 1, "{calls}");
    assert!(calls.contains("secret rm --sandbox oo-t-web oo-t-web-cf-api-token -f"), "{calls}");
    assert!(out.contains("no time left to remove secret oo-t-web-gh-token"), "{out}");
    assert_eq!(
        fs::read_to_string(env.state.join("sbx-secrets")).unwrap(),
        "oo-t-web-gh-token api.github.com sbx-oo-bb\n"
    );
}

// Start and Stop can both clean up at once: the one without the lock
// leaves the record to the other. A holder that died is taken over.
#[test]
fn stop_leaves_the_secrets_to_a_live_lock_holder_and_takes_over_a_dead_one() {
    let env = env(&[]);
    stop_with_secrets(&env);
    let mut holder = Command::new("sleep").arg("30").spawn().unwrap();
    let lock = env.state.join("sbx-secrets.lock");
    std::os::unix::fs::symlink(format!("oo-{}", holder.id()), &lock).unwrap();
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "3")]);
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("being removed elsewhere"), "{out}");
    assert!(!env.stub_file("calls").contains("secret rm"), "{}", env.stub_file("calls"));
    assert!(env.state.join("sbx-secrets").is_file());
    assert!(env.state.join("sbx-mode").is_file(), "kept while secrets are on record");
    // Its holder is gone now: the next Stop takes the lock and cleans up.
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(env.stub_file("calls").matches("secret rm").count(), 2, "{out}");
    assert!(!env.state.join("sbx-secrets").exists());
    assert!(lock.symlink_metadata().is_err(), "the lock is let go");
}

// The holder finished with the record while Stop waited: nothing is left to
// read, and Stop says nothing about it.
#[test]
fn stop_after_the_lock_holder_removed_the_record_finds_nothing_to_do() {
    let env = env(&[]);
    stop_with_secrets(&env);
    let lock = env.state.join("sbx-secrets.lock");
    let mut holder = Command::new("sleep").arg("30").spawn().unwrap();
    std::os::unix::fs::symlink(format!("oo-{}", holder.id()), &lock).unwrap();
    let stop = env.command(&env.stop, &[]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    fs::remove_file(env.state.join("sbx-secrets")).unwrap();
    fs::remove_file(&lock).unwrap();
    let _ = holder.kill();
    let _ = holder.wait();
    let out = stop.wait_with_output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(!text.contains("No such file"), "{text}");
    assert!(!env.stub_file("calls").contains("secret rm"), "{text}");
    assert!(lock.symlink_metadata().is_err());
}

/// The lock code of a script: from lock_holder through unlock_secrets.
fn lock_code(script: &str) -> &str {
    let from = script.find("# The pid holding the secrets lock").unwrap();
    let to = script[from..].find("\nunlock_secrets()").unwrap() + from;
    let to = script[to..].find("\n}\n").unwrap() + to + 3;
    &script[from..to]
}

// The contention tests run Stop's copy: Start's must be the same but for
// the pid it holds the lock as.
#[test]
fn start_and_stop_share_the_lock_code() {
    assert_eq!(lock_code(SBX.start).replace("$SCRIPT_PID", "$$"), lock_code(SBX.stop));
}

/// The lock functions of the stop script (the start script has the same),
/// run by `contenders` processes at once in `state`, each holding the lock
/// for 0.2 s. The log has "in <pid>" and "out <pid>" lines.
fn contend_for_the_lock(state: &Path, contenders: usize) -> String {
    let script = state.join("contender.sh");
    fs::write(
        &script,
        format!(
            "STATE=\"$1\"\nLOCK_PID=$$\n{}\nlock_secrets 30 || {{ echo \"fail $$\" >>\"$STATE/log\"; exit 1; }}\necho \"in $$\" >>\"$STATE/log\"\nsleep 0.2\necho \"out $$\" >>\"$STATE/log\"\nunlock_secrets\n",
            lock_code(SBX.stop)
        ),
    )
    .unwrap();
    let kids: Vec<Child> = (0..contenders)
        .map(|_| Command::new("bash").arg(&script).arg(state).spawn().unwrap())
        .collect();
    for mut k in kids {
        k.wait().unwrap();
    }
    fs::read_to_string(state.join("log")).unwrap_or_default()
}

fn one_at_a_time(log: &str, contenders: usize) {
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), contenders * 2, "{log}");
    for pair in lines.chunks(2) {
        let pid = pair[0].strip_prefix("in ").expect(log);
        assert_eq!(pair[1], format!("out {pid}"), "two held the lock at once:\n{log}");
    }
}

// Several contenders see the same dead holder: only one takes the lock
// over, and they hold it one at a time.
#[test]
fn contenders_for_a_dead_holders_lock_hold_it_one_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let mut dead = Command::new("true").spawn().unwrap();
    let pid = dead.id();
    dead.wait().unwrap();
    std::os::unix::fs::symlink(format!("oo-{pid}"), tmp.path().join("sbx-secrets.lock")).unwrap();
    let log = contend_for_the_lock(tmp.path(), 6);
    one_at_a_time(&log, 6);
    assert!(tmp.path().join("sbx-secrets.lock").symlink_metadata().is_err());
}

// A lock that names no pid (left in an old form, or cut short) is taken
// over too, never waited on for good.
#[test]
fn a_lock_naming_no_pid_is_taken_over() {
    for junk in ["oo-", "oo-0", "nonsense"] {
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(junk, tmp.path().join("sbx-secrets.lock")).unwrap();
        let log = contend_for_the_lock(tmp.path(), 3);
        one_at_a_time(&log, 3);
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("sbx-secrets.lock")).unwrap();
    one_at_a_time(&contend_for_the_lock(tmp.path(), 2), 2);
}

#[test]
fn a_secret_stop_cannot_remove_is_retried_and_stays_on_record_without_holding_back_gone() {
    let env = env(&[]);
    stop_with_secrets(&env);
    env.set("secret-rm.fail", "");
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "30")]);
    assert_eq!(code, 0, "{out}");
    assert!(env.report().ends_with("gone=1\n"));
    let calls = env.stub_file("calls");
    assert_eq!(calls.matches("secret rm --sandbox oo-t-web oo-t-web-cf-api-token -f").count(), 3, "{calls}");
    assert_eq!(calls.matches("secret rm --sandbox oo-t-web oo-t-web-gh-token -f").count(), 3, "{calls}");
    assert!(out.contains("could not remove secret"), "{out}");
    assert!(
        out.contains("to remove it yourself: sbx --cloud secret rm --sandbox oo-t-web oo-t-web-gh-token -f"),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(env.state.join("sbx-secrets")).unwrap(),
        "oo-t-web-cf-api-token api.cloudflare.com sbx-oo-aa\noo-t-web-gh-token api.github.com sbx-oo-bb\n"
    );
}

#[test]
fn stop_keeps_the_secrets_while_the_sandbox_is_still_there() {
    let env = env(&[]);
    stop_with_secrets(&env);
    env.set("rm.keeps", "");
    let (code, out) = env.run(&env.stop, &[("OO_SBX_STOP_BUDGET", "2")]);
    assert_ne!(code, 0, "{out}");
    assert!(!env.stub_file("calls").contains("secret rm"), "{}", env.stub_file("calls"));
    assert!(env.state.join("sbx-secrets").is_file());
}

// ---- start: checks before anything is created ------------------------------

#[test]
fn start_without_app_port_fails_before_creating_anything() {
    let env = env(&[("APP_PORT", "''")]);
    let (code, _) = env.run(&env.start, &[]);
    assert_eq!(code, 1);
    assert_eq!(env.report(), "note=set APP_PORT in start.sh\n");
    assert!(!env.created());
}

#[test]
fn start_with_an_app_port_out_of_range_fails_before_creating_anything() {
    for port in ["0", "65536", "08080", "123456789012345678901", "80a"] {
        let env = env(&[("APP_PORT", port)]);
        let (code, out) = env.run(&env.start, &[]);
        assert_eq!(code, 1, "{port}: {out}");
        assert_eq!(env.report(), "note=APP_PORT must be a port number from 1 to 65535\n", "{port}");
        assert!(env.stub_file("calls").is_empty(), "{port}: sbx not called");
    }
}

#[test]
fn start_with_an_sbx_cloud_other_than_0_or_1_fails_before_creating_anything() {
    let env = env(&[("SBX_CLOUD", "yes")]);
    let (code, _) = env.run(&env.start, &[]);
    assert_eq!(code, 1);
    assert_eq!(env.report(), "note=SBX_CLOUD must be 1 (cloud) or 0 (a local VM)\n");
    assert!(!env.created());
}

#[test]
fn start_without_run_cmd_or_compose_file_fails_before_creating_anything() {
    let env = env(&[("RUN_CMD", "''")]);
    let (code, _) = env.run(&env.start, &[]);
    assert_eq!(code, 1);
    assert_eq!(env.report(), "note=set RUN_CMD in start.sh\n");
    assert!(!env.created());
}

#[test]
fn start_when_sbx_is_not_signed_in_says_so_before_creating_anything() {
    let env = env(&[]);
    env.set("ls.fail", "");
    let (code, _) = env.run(&env.start, &[]);
    assert_eq!(code, 1);
    assert_eq!(env.report(), "note=error: not signed in to Docker\n");
    assert!(!env.created());
}

#[test]
fn start_without_sbx_on_path_says_so() {
    let env = env(&[]);
    fs::remove_file(env.stub.join("bin/sbx")).unwrap();
    let (code, _) = env.run(&env.start, &[]);
    assert_eq!(code, 1);
    assert_eq!(env.report(), "note=sbx not found on PATH\n");
}

// ---- start: the sandbox ----------------------------------------------------

#[test]
fn start_records_the_mode_before_create_and_the_id_right_after() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert_eq!(env.stub_file("events"), "mode-at-create=cloud ids-before=0\n");
    assert_eq!(fs::read_to_string(env.state.join("sbx-mode")).unwrap(), "cloud\n");
    let report = env.report();
    assert_eq!(report.lines().next(), Some("id=sbx_test123"), "{report}");
    let calls = env.stub_file("calls");
    assert!(
        calls.contains("--no-input --cloud create --name oo-t-web --cpus 2 --memory 4g --ttl 30m --on-timeout delete shell"),
        "{calls}"
    );
    // The link is a local forward over the one SSH connection.
    let ssh = env.stub_file("ssh.calls");
    assert!(ssh.contains(&format!("-L {}:localhost:8080", env.port)), "{ssh}");
    assert!(!report.contains("gone=1"));
}

#[test]
fn start_reuses_a_sandbox_left_under_its_name() {
    let env = env(&[]);
    env.set("ls.json", r#"[{"id":"sbx_orphan1","name":"oo-t-web","status":"running"}]"#);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(!env.created());
    assert!(env.report().starts_with("id=sbx_orphan1\n"), "{}", env.report());
}

#[test]
fn redeploy_reuses_the_carried_id_and_restarts_the_project_once() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_kept\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    // A Redeploy: the tab ends, start runs again with the carried id.
    let group = format!("-{}", child.id());
    let _ = Command::new("kill").args(["-HUP", "--", &group]).status();
    wait_exit(&mut child, 5).expect("start ends on HUP");
    assert!(!env.stub.join("master.pid").exists(), "the trap closed SSH");
    let first = fs::read_to_string(env.remote(".oo-env/run.pid")).unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(!env.created(), "{}", env.stub_file("calls"));
    assert!(env.output().contains("ending the copy of the project"), "{}", env.output());
    let first_alive = Command::new("kill").args(["-0", first.trim()]).status().unwrap().success();
    assert!(!first_alive, "the first copy was ended");
}

#[test]
fn start_reports_gone_and_exits_0_when_the_sandbox_is_not_found() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set("state", "gone");
    let code = wait_exit(&mut child, 10);
    end(&env, &mut child);
    assert_eq!(code, Some(0), "{}", env.output());
    assert!(env.report().ends_with("id=\ngone=1\n"), "{}", env.report());
    assert!(!env.state.join("sbx-mode").exists(), "the mode goes with the sandbox");
    assert!(!env.stub.join("master.pid").exists());
}

#[test]
fn start_exits_1_with_a_note_when_the_sandbox_was_stopped() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set("state", "stopped");
    let code = wait_exit(&mut child, 10);
    end(&env, &mut child);
    assert_eq!(code, Some(1));
    let report = env.report();
    assert!(!report.contains("gone=1"), "{report}");
    assert!(report.contains("note=sandbox was stopped outside openOrchestra; Stop removes it"), "{report}");
}

#[test]
fn an_unreadable_ttl_never_reports_gone() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set("state", "error");
    std::thread::sleep(Duration::from_secs(3));
    let still_running = child.try_wait().unwrap().is_none();
    end(&env, &mut child);
    assert!(still_running, "{}", env.output());
    assert!(!env.report().contains("gone=1"));
}

#[test]
fn start_reports_the_ceiling_while_connected() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    assert!(wait_for(5, || env.report().contains("expires=")), "{}", env.report());
    end(&env, &mut child);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let at: u64 = env
        .report()
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("expires="))
        .unwrap()
        .parse()
        .unwrap();
    assert!(at > now + 3500 && at <= now + 3600, "{at} vs {now}");
}

#[test]
fn the_project_exiting_ends_start_with_a_note() {
    let env = env(&[("RUN_CMD", "'echo project-up; sleep 1; exit 3'")]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let code = wait_exit(&mut child, 10);
    end(&env, &mut child);
    assert_eq!(code, Some(1), "{}", env.output());
    assert!(env.report().contains("note=the project exited (status 3)"), "{}", env.report());
    assert!(!env.report().contains("gone=1"));
}

#[test]
fn an_empty_run_cmd_runs_compose_when_there_is_a_compose_file() {
    let env = env(&[("RUN_CMD", "''")]);
    fs::write(env.wt.join("compose.yaml"), "services: {}\n").unwrap();
    let mut child = env.spawn_start(&[]);
    let ran = wait_for(15, || !env.stub_file("docker.calls").is_empty());
    end(&env, &mut child);
    assert!(ran, "{}\n{}", env.output(), env.report());
    assert_eq!(env.stub_file("docker.calls"), "compose up --build --remove-orphans\n");
}

#[test]
fn kill_9_of_start_closes_the_connection() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    assert!(env.stub.join("master.pid").exists());
    let _ = Command::new("kill").args(["-KILL", &child.id().to_string()]).status();
    let _ = child.wait();
    let closed = wait_for(5, || !env.stub.join("master.pid").exists());
    end(&env, &mut child);
    assert!(closed, "the watchdog closed the SSH master");
}

// ---- sync ----------------------------------------------------------------------

#[test]
fn edits_and_deletions_reach_the_sandbox_and_ignored_files_stay() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[("SYNC_ALSO", "'.env.local'")]);
    fs::write(env.wt.join(".env.local"), "LOCAL=1\n").unwrap();
    fs::write(env.wt.join("gone.txt"), "bye\n").unwrap();
    fs::create_dir_all(env.wt.join("sub/deeper")).unwrap();
    fs::write(env.wt.join("sub/deeper/inner.txt"), "in\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("app.txt").is_file()
        && ws("gone.txt").is_file()
        && ws(".env.local").is_file()
        && !ws("ignored.txt").exists()
        && !ws("node_modules").exists()
        && !ws(".git").exists();
    // What the sandbox makes itself survives syncs: in an ignored folder
    // the Mac has (node_modules) or does not have (dist).
    fs::create_dir_all(ws("node_modules")).unwrap();
    fs::write(ws("node_modules/theirs.js"), "x\n").unwrap();
    fs::create_dir_all(ws("dist")).unwrap();
    fs::write(ws("dist/out.js"), "x\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v2\n").unwrap();
    fs::remove_file(env.wt.join("gone.txt")).unwrap();
    fs::remove_dir_all(env.wt.join("sub")).unwrap();
    let synced = wait_for(10, || {
        fs::read_to_string(ws("app.txt")).ok().as_deref() == Some("v2\n")
            && !ws("gone.txt").exists()
            && !ws("sub").exists()
    });
    end(&env, &mut child);
    assert!(first, "first sync: {:?}", fs::read_dir(env.remote("workspace")).map(|d| d.count()));
    assert!(synced, "{}", env.output());
    assert!(ws("node_modules/theirs.js").is_file());
    assert!(ws("dist/out.js").is_file(), "a sandbox-only ignored folder survives");
    assert!(!env.report().contains("stale=1"), "{}", env.report());
}

// The SYNC_ALSO path is the last ignored entry git lists: the exclude list
// must still be written, and the other ignored files still left out.
#[test]
fn a_sync_also_path_listed_last_among_ignored_files_still_syncs() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[("SYNC_ALSO", "'zz.env'")]);
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\nzz.env\n").unwrap();
    fs::write(env.wt.join("zz.env"), "LOCAL=1\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("app.txt").is_file()
        && ws("zz.env").is_file()
        && !ws("ignored.txt").exists()
        && !ws("node_modules").exists();
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("ignored.txt"), "changed, still local\n").unwrap();
    fs::write(env.wt.join("zz.env"), "LOCAL=2\n").unwrap();
    let synced = wait_for(10, || fs::read_to_string(ws("zz.env")).ok().as_deref() == Some("LOCAL=2\n"));
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(synced, "{}", env.output());
    assert!(!ws("ignored.txt").exists(), "an ignored file stays on the Mac");
}

// Git's ignored paths are literal: one in a Next.js-style [slug] folder must
// stay on the Mac, and must not stand for a tracked neighbour (app/s/...).
#[test]
fn an_ignored_path_with_brackets_stays_and_its_tracked_neighbour_syncs() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\n/app/\\[slug\\]/debug.log\n").unwrap();
    fs::create_dir_all(env.wt.join("app/[slug]")).unwrap();
    fs::create_dir_all(env.wt.join("app/s")).unwrap();
    fs::write(env.wt.join("app/[slug]/debug.log"), "local log\n").unwrap();
    fs::write(env.wt.join("app/[slug]/page.js"), "page\n").unwrap();
    fs::write(env.wt.join("app/s/debug.log"), "tracked v1\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("app/[slug]/page.js").is_file()
        && !ws("app/[slug]/debug.log").exists()
        && fs::read_to_string(ws("app/s/debug.log")).ok().as_deref() == Some("tracked v1\n");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app/s/debug.log"), "tracked v2\n").unwrap();
    let synced = wait_for(10, || {
        fs::read_to_string(ws("app/s/debug.log")).ok().as_deref() == Some("tracked v2\n")
    });
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(synced, "a tracked neighbour's edit syncs: {}", env.output());
    assert!(!ws("app/[slug]/debug.log").exists(), "the ignored log stays on the Mac");
}

// rsync's file list must hold every file: a name rsync would read as a
// comment (# or ;), and the files of a folder git lists whole (a repo
// inside this one).
#[test]
fn comment_like_names_and_a_nested_repo_folder_are_sent() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::write(env.wt.join("#notes.md"), "n\n").unwrap();
    fs::write(env.wt.join(";semi.txt"), "s\n").unwrap();
    fs::create_dir_all(env.wt.join("vendored/lib")).unwrap();
    git(&env.wt.join("vendored"), &["init", "-q"]);
    fs::write(env.wt.join("vendored/lib/code.js"), "c\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    assert!(ws("#notes.md").is_file(), "{}", env.output());
    assert!(ws(";semi.txt").is_file());
    assert!(ws("vendored/lib/code.js").is_file());
    let sent = fs::read_to_string(env.state.join("sbx-sent")).unwrap();
    assert!(sent.lines().any(|l| l == "#notes.md"), "{sent}");
    assert!(sent.lines().any(|l| l == "vendored/lib/code.js"), "{sent}");
}

// The lists are one path a line: a file named "visible\n.env" must not
// stand for the git-ignored .env, which stays on the Mac.
#[test]
fn a_name_with_a_line_break_is_not_sent_and_does_not_send_an_ignored_file() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\n.env\n").unwrap();
    fs::write(env.wt.join(".env"), "SECRET=1\n").unwrap();
    fs::write(env.wt.join("visible\n.env"), "x\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    assert!(ws("app.txt").is_file(), "{}", env.output());
    assert!(!ws(".env").exists(), "the ignored .env stays on the Mac");
    assert!(!ws("visible").exists());
    assert!(!ws("visible\n.env").exists());
    assert!(env.output().contains("its name has a line break"), "{}", env.output());
    let sent = fs::read_to_string(env.state.join("sbx-sent")).unwrap();
    assert!(!sent.lines().any(|l| l == ".env" || l == "visible"), "{sent}");
}

// A SYNC_ALSO file inside an ignored folder is sent, and its edits too; the
// folder's other files are not.
#[test]
fn a_sync_also_file_inside_an_ignored_folder_syncs_alone() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[("SYNC_ALSO", "'private/example.env'")]);
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\nprivate/\n").unwrap();
    fs::create_dir_all(env.wt.join("private")).unwrap();
    fs::write(env.wt.join("private/example.env"), "A=1\n").unwrap();
    fs::write(env.wt.join("private/other.txt"), "stays\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = fs::read_to_string(ws("private/example.env")).ok().as_deref() == Some("A=1\n");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("private/example.env"), "A=2\n").unwrap();
    let synced = wait_for(10, || {
        fs::read_to_string(ws("private/example.env")).ok().as_deref() == Some("A=2\n")
    });
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(synced, "{}", env.output());
    assert!(!ws("private/other.txt").exists(), "its ignored neighbour stays on the Mac");
}

// rsync is given the list it records: a file the list does not hold (made
// after it, say) is never sent untracked.
#[test]
fn rsync_sends_exactly_the_recorded_list() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("rsync.calls");
    assert!(calls.contains("--files-from="), "{calls}");
    assert!(!calls.contains("--exclude-from"), "{calls}");
    let sent = fs::read_to_string(env.state.join("sbx-sent")).unwrap();
    assert_eq!(sent, ".gitignore\napp.txt\n");
}

// A deletion the sandbox refuses stays on the sent list, and is tried again
// on its own (no edit needed) until it works: a folder it cannot write to,
// or one it cannot even look into (the file then seems absent).
#[test]
fn a_deletion_the_sandbox_refuses_is_tried_again() {
    refused_deletion_is_retried(0o555);
}

#[test]
fn a_deletion_under_a_folder_without_search_permission_is_tried_again() {
    refused_deletion_is_retried(0o644);
}

fn refused_deletion_is_retried(locked_mode: u32) {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::create_dir_all(env.wt.join("locked")).unwrap();
    fs::write(env.wt.join("locked/x.txt"), "x\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("locked/x.txt").is_file();
    let mode = |m: u32| fs::set_permissions(ws("locked"), fs::Permissions::from_mode(m)).unwrap();
    mode(locked_mode);
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_dir_all(env.wt.join("locked")).unwrap();
    let said = wait_for(10, || env.output().contains("could not delete locked/x.txt in the sandbox"));
    let kept = fs::read_to_string(env.state.join("sbx-sent")).unwrap_or_default();
    // No worktree edit from here on: the retry starts by itself.
    mode(0o755);
    let deleted = wait_for(10, || !ws("locked").exists());
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(said, "{}", env.output());
    assert!(kept.contains("locked/x.txt"), "{kept}");
    assert!(deleted, "{}", env.output());
    assert!(!env.report().contains("stale=1"), "{}", env.report());
}

// A synced file that becomes a folder: its old path is no file to retry.
#[test]
fn a_synced_file_that_becomes_a_folder_syncs_and_is_not_retried() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::write(env.wt.join("thing"), "a file\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("thing").is_file();
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_file(env.wt.join("thing")).unwrap();
    fs::create_dir_all(env.wt.join("thing")).unwrap();
    fs::write(env.wt.join("thing/inner.txt"), "in\n").unwrap();
    let synced = wait_for(10, || ws("thing/inner.txt").is_file());
    std::thread::sleep(Duration::from_millis(500));
    end(&env, &mut child);
    let sent = fs::read_to_string(env.state.join("sbx-sent")).unwrap_or_default();
    assert!(first, "{}", env.output());
    assert!(synced, "{}", env.output());
    assert!(!sent.lines().any(|l| l == "thing"), "{sent}");
    assert!(!env.output().contains("could not delete"), "{}", env.output());
}

// After a branch switch, say, a synced folder can become a file of the same
// name: the sandbox's folder must give way, not fail every sync.
#[test]
fn a_synced_folder_that_becomes_a_file_is_replaced_in_the_sandbox() {
    if real_rsync().is_none() {
        eprintln!("no rsync here; skipped");
        return;
    }
    let env = env(&[]);
    fs::create_dir_all(env.wt.join("thing")).unwrap();
    fs::write(env.wt.join("thing/inner.txt"), "in\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("thing/inner.txt").is_file();
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_dir_all(env.wt.join("thing")).unwrap();
    fs::write(env.wt.join("thing"), "now a file\n").unwrap();
    let synced = wait_for(10, || fs::read_to_string(ws("thing")).ok().as_deref() == Some("now a file\n"));
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(synced, "{}\nreport:\n{}", env.output(), env.report());
    assert!(!env.report().contains("stale=1"), "{}", env.report());
}

// A sync past OO_SBX_SYNC_TIMEOUT ends its rsync, not only the shell that
// ran it, before the next one starts: two would write the same files.
#[test]
fn a_timed_out_sync_ends_its_rsync_before_the_next() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[("OO_SBX_SYNC_TIMEOUT", "1")]);
    running(&env, &mut child);
    env.set("rsync.hang", "");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v2\n").unwrap();
    let hung = wait_for(10, || !env.stub_file("rsync.hung").is_empty());
    let pid = env.stub_file("rsync.hung").lines().next().unwrap_or("").to_string();
    let alive = |pid: &str| {
        Command::new("ps").args(["-o", "stat=", "-p", pid]).output().ok().is_some_and(|o| {
            let st = String::from_utf8_lossy(&o.stdout).trim().to_string();
            !st.is_empty() && !st.starts_with('Z')
        })
    };
    let ended = wait_for(10, || !alive(&pid));
    let said = wait_for(5, || env.output().contains("sync failed: timed out after 1s"));
    fs::remove_file(env.stub.join("rsync.hang")).unwrap();
    end(&env, &mut child);
    for p in env.stub_file("rsync.hung").lines() {
        let _ = Command::new("kill").args(["-KILL", p]).output();
    }
    assert!(hung, "{}", env.output());
    assert!(ended, "the hung rsync {pid} was ended: {}", env.output());
    assert!(said, "{}", env.output());
}

// An rsync that ignores TERM is killed, and has exited before the retry
// starts.
#[test]
fn a_timed_out_rsync_that_ignores_term_is_gone_before_the_retry() {
    timed_out_rsync_is_gone_before_the_retry("rsync.deaf");
}

// The same for a process rsync started itself (its ssh): the timeout ends
// that one too, and waits for it.
#[test]
fn a_timed_out_rsyncs_own_child_is_gone_before_the_retry() {
    timed_out_rsync_is_gone_before_the_retry("rsync.deaf-kid");
}

fn timed_out_rsync_is_gone_before_the_retry(flag: &str) {
    let env = env(&[]);
    let mut child = env.spawn_start(&[("OO_SBX_SYNC_TIMEOUT", "1")]);
    running(&env, &mut child);
    let calls_before = env.stub_file("rsync.calls").lines().count();
    env.set(flag, "");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v2\n").unwrap();
    let hung = wait_for(10, || !env.stub_file("rsync.hung").is_empty());
    // The hang, then the retry after it.
    let retried = wait_for(20, || env.stub_file("rsync.calls").lines().count() >= calls_before + 2);
    end(&env, &mut child);
    for left in ["sleep 63", "sleep 64", "sleep 65"] {
        let _ = Command::new("pkill").args(["-KILL", "-f", left]).output();
    }
    assert!(hung, "{}", env.output());
    assert!(retried, "{}", env.output());
    assert_eq!(env.stub_file("rsync.overlap"), "", "a retry ran beside the killed rsync or its child");
}

#[test]
fn a_change_that_cannot_be_sent_shows_stale_until_it_is() {
    let env = env(&[]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set("rsync.fail", "");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v3\n").unwrap();
    let stale = wait_for(10, || env.report().contains("stale=1"));
    fs::remove_file(env.stub.join("rsync.fail")).unwrap();
    let fresh = wait_for(10, || env.report().ends_with("stale=0\n") || env.report().contains("stale=0"));
    end(&env, &mut child);
    assert!(stale, "{}", env.report());
    assert!(fresh, "{}", env.report());
}

// ---- secrets ---------------------------------------------------------------------

const VALUE: &str = "oo-check-value-7f3a";

#[test]
fn secrets_go_on_stdin_scoped_to_the_sandbox_and_nowhere_else() {
    let env = env(&[(
        "SBX_SECRETS",
        "'CF_API_TOKEN=api.cloudflare.com OTHER_KEY=api.example.com:X-Api-Key'",
    )]);
    // OTHER_KEY comes from a git-ignored .env, quotes removed.
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\n.env\n").unwrap();
    fs::write(env.wt.join(".env"), "OTHER_KEY=\"from-dotenv\"\n").unwrap();
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("calls");
    let sets: Vec<&str> = calls.lines().filter(|l| l.contains("set-custom")).collect();
    assert_eq!(sets.len(), 2, "{calls}");
    for set in &sets {
        assert!(set.starts_with("--no-input --cloud secret set-custom --sandbox oo-t-web "), "{set}");
        assert!(set.contains(" --value-stdin"), "{set}");
        assert!(!set.contains(VALUE) && !set.contains("from-dotenv"), "{set}");
    }
    assert!(sets[0].contains("--host api.cloudflare.com --env CF_API_TOKEN"), "{}", sets[0]);
    assert!(sets[0].contains("--name oo-t-web-cf-api-token"), "{}", sets[0]);
    assert!(sets[1].contains("--name oo-t-web-other-key") && sets[1].contains("--header X-Api-Key"));
    assert_eq!(env.stub_file("secret-stdin.0"), VALUE);
    assert_eq!(env.stub_file("secret-stdin.1"), "from-dotenv");
    // Recorded for stop: names, hosts and placeholders, no values.
    let rec = fs::read_to_string(env.state.join("sbx-secrets")).unwrap();
    assert_eq!(rec.lines().count(), 2, "{rec}");
    assert!(rec.starts_with("oo-t-web-cf-api-token api.cloudflare.com sbx-oo-"), "{rec}");
    for text in [rec.as_str(), &env.report(), &env.output(), &env.stub_file("ssh.calls")] {
        assert!(!text.contains(VALUE) && !text.contains("from-dotenv"), "{text}");
    }
    // The project sees the placeholder.
    let ph = rec.lines().next().unwrap().split(' ').nth(2).unwrap();
    assert!(sets[0].contains(&format!("--placeholder {ph}")), "{}", sets[0]);
}

// A secret stored on a running sandbox never reached it in a check against
// the real service, so they are stored first.
#[test]
fn secrets_are_stored_before_the_sandbox_is_created() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("calls");
    let at = |what: &str| calls.lines().position(|l| l.contains(what));
    let (set, create) = (at("set-custom"), at(" create "));
    assert!(set.is_some() && create.is_some() && set < create, "{calls}");
}

#[test]
fn a_reused_sandbox_is_not_sent_new_secrets_and_start_says_so() {
    let env = env(&[
        ("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'"),
        ("RUN_CMD", "'echo \"project-up token=$CF_API_TOKEN\"; sleep 20'"),
    ]);
    fs::write(&env.report, "id=sbx_kept\n").unwrap();
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(!env.stub_file("calls").contains("set-custom"), "{}", env.stub_file("calls"));
    let out = env.output();
    assert!(out.contains("CF_API_TOKEN not in sandbox sbx_kept"), "{out}");
    assert!(out.contains("token=sbx-oo-"), "{out}");
    // Recorded all the same, so stop removes it if it is there.
    let rec = fs::read_to_string(env.state.join("sbx-secrets")).unwrap();
    assert!(rec.starts_with("oo-t-web-cf-api-token "), "{rec}");
    // The next Redeploy still says so: the record does not make it applied.
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    let out = env.output();
    assert!(out.contains("CF_API_TOKEN not in sandbox sbx_kept"), "second Redeploy: {out}");
    // A new sandbox gets it, and the warning goes.
    env.set("state", "gone");
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(!env.output().contains("not in sandbox"), "{}", env.output());
    assert!(!env.state.join("sbx-secrets.pending").exists());
}

// The carried sandbox is gone and no new one could be made: the report must
// not keep the old id, or the task shows Left running for nothing.
#[test]
fn a_gone_carried_sandbox_is_forgotten_even_when_create_fails() {
    let env = env(&[]);
    fs::write(&env.report, "id=sbx_old1\n").unwrap();
    env.set("state", "gone");
    env.set("create.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    let last_id = env.report().lines().filter_map(|l| l.strip_prefix("id=")).next_back().map(str::to_string);
    assert_eq!(last_id.as_deref(), Some(""), "{}", env.report());
}

#[test]
fn a_failed_create_removes_the_secrets_it_stored() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    env.set("create.fail", "");
    let (code, out) = env.run(&env.start, &[("CF_API_TOKEN", VALUE)]);
    assert_eq!(code, 1, "{out}");
    assert!(env.report().contains("note=create failed: error: create broke"), "{}", env.report());
    let calls = env.stub_file("calls");
    assert!(calls.contains("secret rm --sandbox oo-t-web oo-t-web-cf-api-token -f"), "{calls}");
    assert!(!env.state.join("sbx-secrets").exists());
}

// create failed and no list could be read after it: a sandbox may exist,
// so its secrets stay on record for Stop, which finds it by name.
#[test]
fn an_unconfirmed_create_keeps_the_secrets_for_stop() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    env.set("create.fail", "");
    env.set("create.breaks-ls", "");
    let (code, out) = env.run(&env.start, &[("CF_API_TOKEN", VALUE)]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("could not tell whether a sandbox was made"), "{out}");
    assert!(!env.stub_file("calls").contains("secret rm"), "{}", env.stub_file("calls"));
    assert!(env.state.join("sbx-secrets").is_file());
    assert!(env.state.join("sbx-mode").is_file());
}

#[test]
fn an_expired_sandbox_takes_its_secrets_out_of_the_store() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    env.set("state", "gone");
    assert_eq!(wait_exit(&mut child, 10), Some(0), "{}", env.output());
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
    let calls = env.stub_file("calls");
    assert!(calls.contains("secret rm --sandbox oo-t-web oo-t-web-cf-api-token -f"), "{calls}");
    assert!(!env.state.join("sbx-secrets").exists());
}

#[test]
fn a_secret_that_cannot_be_removed_on_expiry_stays_on_record_and_start_says_so() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    env.set("secret-rm.fail", "");
    env.set("state", "gone");
    assert_eq!(wait_exit(&mut child, 15), Some(0), "{}", env.output());
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
    let calls = env.stub_file("calls");
    assert_eq!(calls.lines().filter(|l| l.contains("secret rm ")).count(), 3, "{calls}");
    assert!(
        env.output().contains("could not remove secret oo-t-web-cf-api-token (api.cloudflare.com)"),
        "{}",
        env.output()
    );
    let rec = fs::read_to_string(env.state.join("sbx-secrets")).unwrap();
    assert!(rec.starts_with("oo-t-web-cf-api-token api.cloudflare.com sbx-oo-"), "{rec}");
    assert!(env.state.join("sbx-mode").is_file(), "kept while secrets are on record");
}

#[test]
fn a_new_sandbox_clears_secrets_an_earlier_one_left() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    fs::write(env.state.join("sbx-secrets"), "oo-t-web-old-key api.example.com sbx-oo-old\n").unwrap();
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("calls");
    let at = |what: &str| calls.lines().position(|l| l.contains(what));
    let (rm, set) = (at("secret rm --sandbox oo-t-web oo-t-web-old-key -f"), at("set-custom"));
    assert!(rm.is_some() && rm < set, "{calls}");
    let rec = fs::read_to_string(env.state.join("sbx-secrets")).unwrap();
    assert!(!rec.contains("old-key") && rec.contains("oo-t-web-cf-api-token"), "{rec}");
}

#[test]
fn storing_a_secret_is_retried_once_it_fails() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    env.set("set-custom.fail-once", "");
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("calls");
    assert_eq!(calls.lines().filter(|l| l.contains("set-custom")).count(), 2, "{calls}");
    assert_eq!(env.stub_file("secret-stdin.0"), VALUE);
    assert!(!env.report().contains("note=could not store"), "{}", env.report());
}

#[test]
fn the_project_sees_placeholders_not_values() {
    let env = env(&[
        ("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'"),
        ("RUN_CMD", "'echo \"project-up token=$CF_API_TOKEN\"; sleep 20'"),
    ]);
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(env.output().contains("token=sbx-oo-"), "{}", env.output());
    assert!(!env.output().contains(VALUE));
}

fn refused(settings: &[(&str, &str)], prep: impl FnOnce(&Env), extra: &[(&str, &str)], note: &str) {
    let env = env(settings);
    prep(&env);
    let (code, out) = env.run(&env.start, extra);
    assert_eq!(code, 1, "{out}");
    assert_eq!(env.report(), format!("note={note}\n"));
    assert!(!env.created(), "nothing created");
    assert!(!env.stub_file("calls").contains("set-custom"));
    assert!(!out.contains(VALUE), "{out}");
}

#[test]
fn a_secret_without_a_value_is_refused_before_create() {
    refused(
        &[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")],
        |_| {},
        &[],
        "set CF_API_TOKEN in .env or the environment (SBX_SECRETS)",
    );
}

#[test]
fn a_wildcard_or_ip_host_is_refused_before_create() {
    for host in ["*.cloudflare.com", "10.0.0.1", "https://api.cloudflare.com"] {
        let entry = format!("'CF_API_TOKEN={host}'");
        refused(
            &[("SBX_SECRETS", &entry)],
            |_| {},
            &[("CF_API_TOKEN", VALUE)],
            &format!("SBX_SECRETS host must be a DNS name: CF_API_TOKEN={host}"),
        );
    }
}

// API_KEY, API__KEY and api_key all become sbx's secret <env>-api-key: the
// second would replace the first's value.
#[test]
fn secret_names_that_share_a_store_name_are_refused_before_create() {
    for second in ["API__KEY", "api_key"] {
        let entries = format!("'API_KEY=api.example.com {second}=api.other.com'");
        refused(
            &[("SBX_SECRETS", &entries)],
            |_| {},
            &[("API_KEY", VALUE), (second, VALUE)],
            &format!("SBX_SECRETS API_KEY and {second} would share sbx's secret oo-t-web-api-key; rename one"),
        );
    }
}

#[test]
fn a_secret_also_in_a_sync_also_file_is_refused_before_create() {
    refused(
        &[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'"), ("SYNC_ALSO", "'.env.local'")],
        |env| fs::write(env.wt.join(".env.local"), format!("CF_API_TOKEN={VALUE}\n")).unwrap(),
        &[("CF_API_TOKEN", VALUE)],
        "CF_API_TOKEN is in SBX_SECRETS and in synced .env.local; remove one",
    );
}

#[test]
fn a_secret_in_a_file_of_a_sync_also_folder_is_refused_before_create() {
    refused(
        &[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'"), ("SYNC_ALSO", "'config/'")],
        |env| {
            fs::create_dir_all(env.wt.join("config/deep")).unwrap();
            fs::write(env.wt.join("config/plain.txt"), "nothing here\n").unwrap();
            fs::write(env.wt.join("config/deep/dev.env"), format!("CF_API_TOKEN={VALUE}\n")).unwrap();
        },
        &[("CF_API_TOKEN", VALUE)],
        "CF_API_TOKEN is in SBX_SECRETS and in synced config/deep/dev.env; remove one",
    );
}

// A branch switch that stops git ignoring .env must not send the secret in
// it: each sync checks again, and sends nothing while it clashes.
#[test]
fn a_dotenv_that_git_stops_ignoring_is_not_sent_with_a_secret() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")]);
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\n.env\n").unwrap();
    fs::write(env.wt.join(".env"), format!("CF_API_TOKEN={VALUE}\n")).unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let ws = |p: &str| env.remote(&format!("workspace/{p}"));
    let first = ws("app.txt").is_file() && !ws(".env").exists();
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join(".gitignore"), "ignored.txt\nnode_modules/\n").unwrap();
    let said = wait_for(10, || {
        env.output().contains("CF_API_TOKEN is in SBX_SECRETS and in synced .env; nothing is sent")
    });
    let stale = wait_for(5, || env.report().contains("stale=1"));
    end(&env, &mut child);
    assert!(first, "{}", env.output());
    assert!(said, "{}", env.output());
    assert!(stale, "{}", env.report());
    assert!(!ws(".env").exists(), "the .env stays on the Mac");
}

#[test]
fn a_sync_also_folder_without_the_secret_is_fine() {
    let env = env(&[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'"), ("SYNC_ALSO", "'config'")]);
    fs::create_dir_all(env.wt.join("config")).unwrap();
    fs::write(env.wt.join("config/dev.env"), "OTHER=1\n").unwrap();
    let mut child = env.spawn_start(&[("CF_API_TOKEN", VALUE)]);
    running(&env, &mut child);
    end(&env, &mut child);
    assert!(env.created());
}

#[test]
fn a_secret_in_a_dotenv_git_does_not_ignore_is_refused_before_create() {
    refused(
        &[("SBX_SECRETS", "'CF_API_TOKEN=api.cloudflare.com'")],
        |env| fs::write(env.wt.join(".env"), format!("export CF_API_TOKEN='{VALUE}'\n")).unwrap(),
        &[],
        "CF_API_TOKEN is in SBX_SECRETS and in synced .env; remove one",
    );
}

// ---- local ---------------------------------------------------------------------

#[test]
fn local_mode_publishes_the_port_and_stop_removes_by_name() {
    let env = env(&[("SBX_CLOUD", "0")]);
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&env, &mut child);
    let calls = env.stub_file("calls");
    let wt = env.wt.display();
    assert!(
        calls.contains(&format!(
            "--no-input create --name oo-t-web --cpus 2 --memory 4g -p 127.0.0.1:{}:8080 shell {wt}",
            env.port
        )),
        "{calls}"
    );
    assert!(!calls.contains("--cloud"), "{calls}");
    assert!(env.report().starts_with("id=oo-t-web\n"), "{}", env.report());
    assert!(!env.stub_file("ssh.calls").contains(" -M "), "no SSH locally");
    let (code, out) = env.run(&env.stop, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(env.stub_file("calls").contains("--no-input rm --force oo-t-web"));
    assert!(env.report().ends_with("gone=1\n"));
}
