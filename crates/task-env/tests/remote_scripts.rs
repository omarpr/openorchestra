//! The built-in remote backend's start and stop scripts, run against stub
//! `ssh`, `rsync` and `docker` on a temporary PATH. The "machine" is a
//! folder: what the scripts run there over SSH runs locally with HOME set to
//! it, so every remote folder in these tests is inside the test's tempdir.
//! rsync is the real one, which these tests need at /usr/bin/rsync or
//! /bin/rsync (through the scripts' own remote shell and the stub ssh):
//! every Start sends the worktree with it. The stub docker records its calls and keeps the
//! compose project's containers, volumes, networks and published ports in
//! files.
//!
//! The real machine is not used here (see the spec's Validation).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use task_env::builtin::{remote_env, REMOTE_START, REMOTE_STOP};
use task_env::{ComposePlan, Machine};

const STUB_SSH: &str = r#"#!/bin/bash
S="$OO_STUB"
# Each call's argv, one item per field.
# One write, so calls running at once do not interleave.
line=$(printf '%s\037' "$@")
printf '%s\n' "$line" >> "$S/ssh.argv"
printf '%s\n' "$*" >> "$S/ssh.calls"
master_up() { [ -f "$S/master.pid" ] && kill -0 "$(cat "$S/master.pid")" 2>/dev/null; }
unreachable() { echo "ssh: connect to host build-box.local port 22: Operation timed out" >&2; exit 255; }
case " $* " in
*" -O check "*) master_up && exit 0; echo "Control socket connect: No such file or directory" >&2; exit 255 ;;
*" -O exit "*) p=$(cat "$S/master.pid" 2>/dev/null); [ -n "$p" ] && kill "$p" 2>/dev/null; rm -f "$S/master.pid"; exit 0 ;;
*" -O forward "* | *" -O cancel "*)
  master_up || { echo "Control socket connect: No such file or directory" >&2; exit 255; }
  [ -f "$S/forward.fail" ] && { echo "mux_client_forward: forwarding request failed: Port forwarding failed" >&2; exit 255; }
  for ((i = 1; i <= $#; i++)); do
    [ "${!i}" = -O ] && { j=$((i + 1)); k=$((i + 3)); echo "${!j} ${!k}" >> "$S/forwards"; }
  done
  exit 0 ;;
*" -M "*)
  if [ -f "$S/hostkey.bad" ]; then
    cat >&2 <<'EOF'
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Offending ECDSA key in /Users/me/.ssh/known_hosts:3
Host key for build-box.local has changed and you have requested strict checking.
Host key verification failed.
EOF
    exit 255
  fi
  [ -f "$S/net.down" ] && unreachable
  echo "Warning: Permanently added 'build-box.local' (ED25519) to the list of known hosts." >&2
  echo $$ > "$S/master.pid"
  trap 'rm -f "$S/master.pid"; exit 0' TERM HUP INT
  while :; do sleep 0.1; done ;;
esac
[ -f "$S/net.down" ] && unreachable
mkdir -p "$S/remote-home"
cd "$S/remote-home" || exit 255
cmd="${@: -1}" # quoted: bash 3.2 turns its line breaks into spaces otherwise
if [ "$cmd" = "bash -s" ]; then
  # The script's first line, for the PATH test.
  f=$(mktemp "$S/script.XXXXXX")
  cat > "$f"
  head -n 1 "$f" >> "$S/first-lines"
  HOME="$S/remote-home" exec bash -s < "$f"
fi
printf '%s\n' "$cmd" >> "$S/commands"
HOME="$S/remote-home" exec bash -c "$cmd"
"#;

const STUB_RSYNC: &str = r#"#!/bin/bash
S="$OO_STUB"
# The receiving side, started by the remote shell on the "machine".
[ "$1" = --server ] && exec "$OO_REAL_RSYNC" "$@"
printf '%s\n' "$*" >> "$S/rsync.calls"
[ -f "$S/rsync.fail" ] && { echo "rsync: connection unexpectedly closed" >&2; exit 12; }
exec "$OO_REAL_RSYNC" "$@"
"#;

/// The compose project lives in `$OO_STUB/docker/`: `containers` ("project
/// service state exit" lines), `volumes` and `networks` ("project name"),
/// `publishers` ("project service url:published->target") and `port` (the
/// answer of `compose port`).
const STUB_DOCKER: &str = r#"#!/bin/bash
S="$OO_STUB"
D="$S/docker"
mkdir -p "$D"
touch "$D/containers" "$D/volumes" "$D/networks" "$D/publishers" "$D/bindings"
# containers: "project service state status [id [oneoff]]", the id
# project-service-1 when not given; oneoff is True for docker compose run.
ID='{ id = ($5 != "" ? $5 : $1 "-" $2 "-1") }'
printf '%s\n' "$*" >> "$S/docker.calls"
# docker.hang: a hung daemon, until the flag goes.
while [ -f "$S/docker.hang" ]; do sleep 0.1; done
[ -f "$S/docker.fail" ] && { echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?" >&2; exit 1; }
label() { local a; for a in "${@:2}"; do case $a in "label=com.docker.compose.$1="*) echo "${a#*=*=}"; return ;; esac; done; }
drop() { awk -v p="$2" '$1 != p' "$D/$1" > "$D/$1.tmp"; mv -f "$D/$1.tmp" "$D/$1"; }
has() { for a in "${@:2}"; do [ "$a" = "$1" ] && return 0; done; return 1; }
case "$1" in
compose)
  shift
  P=''
  files=()
  while [ $# -gt 0 ]; do
    case $1 in -p) P=$2; shift 2 ;; -f) files+=("$2"); shift 2 ;; *) break ;; esac
  done
  cmd=$1
  shift
  case $cmd in
  version)
    # compose.version: the version this "machine" has.
    v=$(cat "$S/compose.version" 2>/dev/null || echo 2.29.1)
    if has --short "$@"; then echo "$v"; else echo "Docker Compose version v$v"; fi ;;
  ls)
    [ -f "$S/ls.fail" ] && { echo "compose ls failed" >&2; exit 1; }
    for a in "$@"; do case $a in name=*) n=${a#name=^}; n=${n%\$} ;; esac; done
    awk -v p="$n" '$1 == p { print p; exit }' "$D/containers" ;;
  create | up)
    for f in "${files[@]}"; do [ -f "$f" ] || { echo "open $PWD/$f: no such file or directory" >&2; exit 1; }; done
    # create makes the containers (state created) that up then starts.
    state=running
    if [ "$cmd" = create ]; then
      state=created
      [ -f "$S/create.fail" ] && { echo "failed to solve: process did not complete successfully" >&2; exit 1; }
    else
      printf '%s\n' "${files[*]}" >> "$S/up.files"
      echo "up ids-before=$(grep -c '^id=' "$HARNESS_ENV_FILE" 2>/dev/null) cwd=${PWD#$S/remote-home/}" >> "$S/events"
      [ -f "$S/up.fail" ] && { echo "failed to solve: process did not complete successfully" >&2; exit 1; }
    fi
    drop containers "$P"
    for s in ${OO_STUB_SERVICES:-web db}; do echo "$P $s $state 0" >> "$D/containers"; done
    grep -qx "$P ${P}_data" "$D/volumes" || echo "$P ${P}_data" >> "$D/volumes"
    grep -qx "$P ${P}_default" "$D/networks" || echo "$P ${P}_default" >> "$D/networks"
    drop publishers "$P"
    drop bindings "$P"
    echo "$P $P-web-1 127.0.0.1:->3000/tcp" >> "$D/bindings"
    # bind.extra: "service state binding..." lines, containers whose
    # configured bindings ps -a does not show (not running).
    if [ -f "$S/bind.extra" ]; then
      while read -r s st b; do
        echo "$P $s $st 1" >> "$D/containers"
        echo "$P $P-$s-1 $b" >> "$D/bindings"
      done < "$S/bind.extra"
    fi
    echo "$P web 127.0.0.1:$(cut -d: -f2 "$D/port" 2>/dev/null || echo 32768)->3000" >> "$D/publishers"
    echo "$P db :0->5432" >> "$D/publishers"
    # late: publish.extra and ps.fail act only once up has run (what up
    # starts that create did not show).
    if [ -f "$S/publish.extra" ] && { [ "$cmd" = up ] || [ ! -f "$S/late" ]; }; then
      sed "s/^/$P /" "$S/publish.extra" >> "$D/publishers"
    fi
    [ "$cmd" = create ] && exit 0
    touch "$S/upped"
    # up.partial: up started the stack, then failed.
    [ -f "$S/up.partial" ] && { echo "dependency failed to start: container $P-web-1 is unhealthy" >&2; exit 1; }
    # up.hangs: the daemon stops answering once up is done.
    [ -f "$S/up.hangs" ] && touch "$S/docker.hang"
    echo "Container $P-web-1  Started" >&2 ;;
  ps)
    if [ -f "$S/ps.fail" ] && { [ ! -f "$S/late" ] || [ -f "$S/upped" ]; }; then
      echo "compose ps failed" >&2
      exit 1
    fi
    awk -v p="$P" '$1 == p { print $2 }' "$D/containers" | while read -r s; do
      line=$s
      for pub in $(awk -v p="$P" -v s="$s" '$1 == p && $2 == s { print $3 }' "$D/publishers"); do line="$line $pub"; done
      echo "$line"
    done ;;
  port)
    awk -v p="$P" '$1 == p { f = 1 } END { exit !f }' "$D/containers" || exit 1
    cat "$D/port" 2>/dev/null || echo 127.0.0.1:32768 ;;
  logs)
    echo "web-1  | listening on 3000"
    while awk -v p="$P" '$1 == p && $3 == "running" { f = 1 } END { exit !f }' "$D/containers"; do sleep 0.2; done ;;
  down)
    [ -f "$S/down.fail" ] && { echo "down failed: the project could not be read" >&2; exit 1; }
    [ -f "$S/down.keeps" ] || drop containers "$P"
    drop networks "$P"
    drop publishers "$P"
    drop bindings "$P"
    has -v "$@" && drop volumes "$P"
    [ -f "$S/down.breaks" ] && touch "$S/docker.fail"
    exit 0 ;;
  *) echo "stub docker compose: unknown $cmd" >&2; exit 2 ;;
  esac ;;
ps)
  P=$(label project "$@")
  svc=$(label service "$@")
  o=''
  has label=com.docker.compose.oneoff=False "$@" && o=False
  if has -aq "$@" || has -q "$@"; then
    awk -v p="$P" -v s="$svc" -v o="$o" "$ID"' $1 == p && (s == "" || $2 == s) && (o == "" || $6 != "True") { print id }' "$D/containers"
  else
    awk -v p="$P" '$1 == p { print $2, $3, ($6 == "True" ? "True" : "False") }' "$D/containers"
  fi ;;
inspect)
  shift
  fmt=''
  [ "$1" = -f ] && { fmt=$2; shift 2; }
  rc=0
  for id in "$@"; do
    line=$(awk -v want="$id" "$ID"' id == want { print; exit }' "$D/containers")
    [ -n "$line" ] || { echo "Error: No such object: $id" >&2; rc=1; continue; }
    read -r p s st code _ <<< "$line"
    # net.host: the services on the host network, one a line.
    net=${p}_default
    grep -qx "$s" "$S/net.host" 2>/dev/null && net=host
    case $fmt in
    *PortBindings*) echo "$s net=$net$(awk -v id="$id" '$2 == id { for (i = 3; i <= NF; i++) printf " %s", $i }' "$D/bindings")" ;;
    *) echo "$st $code" ;;
    esac
  done
  exit $rc ;;
rm)
  [ -f "$S/rm.fail" ] && { echo "Error response from daemon: cannot remove container" >&2; exit 1; }
  want=${*: -1}
  [ -f "$S/rm.lies" ] || { awk -v want="$want" "$ID"' id != want' "$D/containers" > "$D/c.tmp"; mv -f "$D/c.tmp" "$D/containers"; } ;;
volume | network)
  file="$1s"
  case $2 in
  ls) P=$(label project "$@"); awk -v p="$P" '$1 == p { print $2 }' "$D/$file" ;;
  rm)
    [ -f "$S/$1-rm.fail" ] && { echo "Error response from daemon: $1 is in use" >&2; exit 1; }
    awk -v n="$3" '$2 != n' "$D/$file" > "$D/$file.tmp"; mv -f "$D/$file.tmp" "$D/$file" ;;
  esac ;;
*) echo "stub docker: unknown $*" >&2; exit 2 ;;
esac
"#;

const NAME: &str = "oo-t-web";
const FOLDER: &str = "openorchestra";

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
    stub: PathBuf,
    state: PathBuf,
    report: PathBuf,
    start: PathBuf,
    stop: PathBuf,
    out: PathBuf,
    data: PathBuf,
    port: u16,
    machine: Machine,
    plan: ComposePlan,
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

/// The real rsync: without it no Start could send its files, so every test
/// that starts one would wait for a link that never comes.
fn real_rsync() -> String {
    ["/usr/bin/rsync", "/bin/rsync"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("these tests need rsync at /usr/bin/rsync or /bin/rsync")
        .to_string()
}

fn machine() -> Machine {
    Machine {
        name: "build-box".into(),
        host: "build-box.local".into(),
        ..Machine::default()
    }
}

fn plan() -> ComposePlan {
    ComposePlan {
        files: vec!["compose.yaml".into(), "compose.override.yaml".into()],
        service: "web".into(),
        target: 3000,
        override_yaml: "services:\n  web:\n    ports: !override [\"127.0.0.1::3000\"]\n".into(),
        warnings: Vec::new(),
    }
}

/// A worktree (a git repo with a compose file, an ignored file and folder),
/// the stubs, and the scripts.
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let wt = root.join("wt");
    let stub = root.join("stub");
    let bin = stub.join("bin");
    let data = root.join("data");
    let state = data.join("environments").join(NAME).join("state");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(stub.join("remote-home")).unwrap();
    write_exe(&bin.join("ssh"), STUB_SSH);
    write_exe(&bin.join("rsync"), STUB_RSYNC);
    write_exe(&bin.join("docker"), STUB_DOCKER);
    git(&wt, &["init", "-q"]);
    fs::write(wt.join(".gitignore"), "ignored.txt\nnode_modules/\n.env\n").unwrap();
    fs::write(wt.join("compose.yaml"), "services:\n  web:\n    build: .\n").unwrap();
    fs::write(wt.join("compose.override.yaml"), "services: {}\n").unwrap();
    fs::write(wt.join("app.txt"), "v1\n").unwrap();
    fs::write(wt.join("ignored.txt"), "local only\n").unwrap();
    fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    fs::create_dir_all(wt.join("node_modules/pkg")).unwrap();
    fs::write(wt.join("node_modules/pkg/index.js"), "x\n").unwrap();
    let start = root.join("remote-start.sh");
    let stop = root.join("remote-stop.sh");
    write_exe(&start, REMOTE_START);
    write_exe(&stop, REMOTE_STOP);
    fs::write(state.join("compose.override.yaml"), plan().override_yaml).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Env {
        report: data.join("environments").join(NAME).join("report"),
        out: root.join("out.txt"),
        root,
        wt,
        stub,
        state,
        start,
        stop,
        data,
        port,
        machine: machine(),
        plan: plan(),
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
    /// The values the app gives the scripts, with `extra` replacing or
    /// adding (an empty key list removes nothing).
    fn values(&self) -> Vec<(String, String)> {
        let mut v = vec![
            (
                "HARNESS_WORKTREE".to_string(),
                self.wt.display().to_string(),
            ),
            ("HARNESS_ENV_NAME".into(), NAME.into()),
            ("HARNESS_ENV_PORT".into(), self.port.to_string()),
            ("HARNESS_ENV_FILE".into(), self.report.display().to_string()),
            ("HARNESS_ENV_DIR".into(), self.state.display().to_string()),
        ];
        v.extend(remote_env(&self.machine, &self.plan, &self.data));
        v
    }

    fn command(&self, script: &Path, extra: &[(&str, &str)], remove: &[&str]) -> Command {
        let mut cmd = Command::new(script);
        cmd.current_dir(&self.wt)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.stub.join("bin").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("OO_STUB", &self.stub)
            .env("OO_REAL_RSYNC", real_rsync())
            .env("OO_REMOTE_TICK", "0.2")
            .env("OO_REMOTE_POLL", "1")
            .env("OO_REMOTE_STALE_AFTER", "1")
            .env("OO_REMOTE_BACKOFF_FIRST", "1")
            .env("OO_REMOTE_BACKOFF_MAX", "1")
            .env("OO_REMOTE_CONNECT_WAIT", "3")
            .env("OO_REMOTE_RETRY_WAIT", "0.2")
            .env("OO_REMOTE_STOP_BUDGET", "20");
        for (k, v) in self.values() {
            if !remove.contains(&k.as_str()) {
                cmd.env(k, v);
            }
        }
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd
    }

    /// Run a script to the end: (exit code, output).
    /// Runs a script to its end. One still running after 60 s (a start
    /// that got past where it should have failed) is ended and fails the
    /// test, instead of hanging it.
    fn run_with(&self, script: &Path, extra: &[(&str, &str)], remove: &[&str]) -> (i32, String) {
        let path = self.root.join("run.txt");
        let out = fs::File::create(&path).unwrap();
        let mut cmd = self.command(script, extra, remove);
        cmd.stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .process_group(0);
        let mut child = Start(spawn_retry(&mut cmd));
        let code = wait_exit(&mut child, 60);
        let text = fs::read_to_string(&path).unwrap_or_default();
        match code {
            Some(code) => (code, text),
            None => {
                end(&mut child);
                panic!("{} still ran after 60 s:\n{text}", script.display());
            }
        }
    }
    fn run(&self, script: &Path, extra: &[(&str, &str)]) -> (i32, String) {
        self.run_with(script, extra, &[])
    }
    fn stop(&self) -> (i32, String) {
        self.run(&self.stop, &[])
    }

    /// Start in the background, in its own process group like a tab.
    fn spawn_start(&self, extra: &[(&str, &str)]) -> Start {
        let out = fs::File::create(&self.out).unwrap();
        let mut cmd = self.command(&self.start, extra, &[]);
        cmd.stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .process_group(0);
        Start(spawn_retry(&mut cmd))
    }
    fn output(&self) -> String {
        fs::read_to_string(&self.out).unwrap_or_default()
    }
    fn unset(&self, name: &str) {
        let _ = fs::remove_file(self.stub.join(name));
    }
    fn forwards(&self) -> String {
        self.stub_file("forwards")
    }
    /// The copy of the worktree on the machine.
    fn copy(&self, rel: &str) -> PathBuf {
        self.remote(&format!("{FOLDER}/{NAME}/{rel}"))
    }
    fn up_calls(&self) -> usize {
        self.stub_file("docker.calls")
            .lines()
            .filter(|l| l.contains(" up -d "))
            .count()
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
    /// A path on the "machine", relative to its home.
    fn remote(&self, rel: &str) -> PathBuf {
        self.stub.join("remote-home").join(rel)
    }
    fn docker(&self, file: &str) -> String {
        self.stub_file(&format!("docker/{file}"))
    }
    fn set_docker(&self, file: &str, body: &str) {
        fs::create_dir_all(self.stub.join("docker")).unwrap();
        fs::write(self.stub.join("docker").join(file), body).unwrap();
    }
    /// Each ssh call's argv.
    fn ssh_argv(&self) -> Vec<Vec<String>> {
        self.stub_file("ssh.argv")
            .lines()
            .map(|l| {
                let mut items: Vec<String> = l.split('\x1f').map(str::to_string).collect();
                items.pop();
                items
            })
            .collect()
    }
    fn masters(&self) -> usize {
        self.ssh_argv()
            .iter()
            .filter(|a| a.iter().any(|x| x == "-M"))
            .count()
    }
    /// What a started environment leaves on the machine: the project
    /// running, its volume and network, and both folders.
    fn deployed(&self) {
        self.set_docker(
            "containers",
            &format!("{NAME} web running 0\n{NAME} db running 0\n"),
        );
        self.set_docker("volumes", &format!("{NAME} {NAME}_data\n"));
        self.set_docker("networks", &format!("{NAME} {NAME}_default\n"));
        self.set_docker("publishers", &format!("{NAME} web 127.0.0.1:32768->3000\n"));
        let copy = self.remote(&format!("{FOLDER}/{NAME}"));
        let own = self.remote(&format!("{FOLDER}/{NAME}.oo"));
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir_all(&own).unwrap();
        fs::write(copy.join("compose.yaml"), "services: {}\n").unwrap();
        fs::write(copy.join("compose.override.yaml"), "services: {}\n").unwrap();
        fs::write(own.join("compose.override.yaml"), "services: {}\n").unwrap();
    }
    fn nothing_on_the_machine(&self) -> bool {
        self.docker("containers").trim().is_empty()
            && self.docker("volumes").trim().is_empty()
            && self.docker("networks").trim().is_empty()
            && !self.remote(&format!("{FOLDER}/{NAME}")).exists()
            && !self.remote(&format!("{FOLDER}/{NAME}.oo")).exists()
    }
}

// ---- stop ---------------------------------------------------------------------

#[test]
fn stop_downs_with_the_files_removes_both_folders_checks_and_reports_gone() {
    let env = env();
    env.deployed();
    fs::write(&env.report, format!("id={NAME}@build-box.local\n")).unwrap();
    let (code, out) = env.stop();
    assert_eq!(code, 0, "{out}");
    assert!(env.nothing_on_the_machine(), "{out}");
    assert!(
        env.remote(FOLDER).is_dir(),
        "only the environment's own folders go"
    );
    assert_eq!(
        env.report(),
        format!("id={NAME}@build-box.local\nid=\ngone=1\n")
    );
    let calls = env.stub_file("docker.calls");
    let lines: Vec<&str> = calls.lines().collect();
    let down = lines
        .iter()
        .position(|l| {
            *l == format!(
                "compose -p {NAME} -f openorchestra/{NAME}/compose.yaml -f openorchestra/{NAME}/compose.override.yaml \
                 -f openorchestra/{NAME}.oo/compose.override.yaml down -v --rmi local --remove-orphans"
            )
        })
        .unwrap_or_else(|| panic!("down with the files: {calls}"));
    let check = lines
        .iter()
        .rposition(|l| *l == format!("compose ls -a -q --filter name=^{NAME}$"))
        .expect("the check");
    assert!(down < check, "{calls}");
    assert!(
        out.contains("nothing of oo-t-web is left on build-box"),
        "{out}"
    );
}

#[test]
fn stop_with_the_folder_gone_downs_by_project_name() {
    let env = env();
    env.deployed();
    fs::remove_dir_all(env.remote(&format!("openorchestra/{NAME}"))).unwrap();
    let (code, out) = env.stop();
    assert_eq!(code, 0, "{out}");
    let calls = env.stub_file("docker.calls");
    assert!(
        calls
            .lines()
            .any(|l| l == format!("compose -p {NAME} down -v --rmi local --remove-orphans")),
        "{calls}"
    );
    assert!(!calls.contains(" -f "), "{calls}");
    assert!(env.nothing_on_the_machine());
    assert!(env.report().ends_with("gone=1\n"));
}

// down could not read the project: what is left is removed by label.
#[test]
fn stop_removes_by_label_what_down_left() {
    let env = env();
    env.deployed();
    env.set("down.fail", "");
    let (code, out) = env.stop();
    assert_eq!(code, 0, "{out}");
    assert!(env.nothing_on_the_machine(), "{out}");
    let calls = env.stub_file("docker.calls");
    assert!(calls.contains(&format!("rm -f {NAME}-web-1")), "{calls}");
    assert!(calls.contains(&format!("volume rm {NAME}_data")), "{calls}");
    assert!(
        calls.contains(&format!("network rm {NAME}_default")),
        "{calls}"
    );
}

#[test]
fn leftovers_stop_cannot_remove_fail_it_without_gone() {
    let env = env();
    env.deployed();
    env.set("down.fail", "");
    env.set("volume-rm.fail", "");
    let (code, out) = env.stop();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(
            "could not remove oo-t-web from build-box: could not remove volume oo-t-web_data"
        ),
        "{out}"
    );
    assert!(!env.report().contains("gone=1"), "{}", env.report());
    assert!(
        !env.remote(&format!("openorchestra/{NAME}")).exists(),
        "the folders still went"
    );
}

// A removal that says it worked proves nothing: only the check does.
#[test]
fn stop_trusts_the_check_not_the_removal() {
    let env = env();
    env.deployed();
    env.set("down.keeps", "");
    env.set("rm.lies", "");
    let (code, out) = env.stop();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("oo-t-web is still on build-box (running) after removing it"),
        "{out}"
    );
    assert!(!env.report().contains("gone=1"));
}

#[test]
fn a_check_that_cannot_run_never_exits_0() {
    // docker stops answering once down ran: the check fails on its first call.
    let env = env();
    env.deployed();
    env.set("down.breaks", "");
    let (code, out) = env.stop();
    assert_eq!(code, 1, "{out}");
    assert!(!env.report().contains("gone=1"));
    // One docker call of the check fails while the others say nothing.
    let env2 = self::env();
    env2.deployed();
    env2.set("ls.fail", "");
    let (code, out) = env2.stop();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("could not check what is left of oo-t-web on build-box: compose ls failed"),
        "{out}"
    );
    assert!(!env2.report().contains("gone=1"));
}

// A folder the check cannot look into could hold the copy.
#[test]
fn a_folder_the_check_cannot_look_into_is_not_nothing() {
    let env = env();
    let dir = env.remote("openorchestra");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o600)).unwrap();
    let (code, out) = env.stop();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(code, 0, "{out}");
    assert!(!env.report().contains("gone=1"));
}

// Three tries, 5 s apart, each given up after 12 s (ssh's ConnectTimeout is
// 10): at most 46 s, under 60 s and well inside M1's 120 s. The test runs
// with shorter waits; the defaults are pinned below.
#[test]
fn stop_on_an_unreachable_machine_fails_after_three_tries() {
    let env = env();
    env.deployed();
    env.set("net.down", "");
    let started = Instant::now();
    let (code, out) = env.stop();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("could not reach build-box: ssh: connect to host build-box.local port 22: Operation timed out"),
        "{out}"
    );
    assert_eq!(env.masters(), 3, "{}", env.stub_file("ssh.calls"));
    assert!(out.contains("trying again in 0.2s"), "{out}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert!(!env.report().contains("gone=1"));
    assert!(
        !env.stub_file("ssh.calls").contains("bash -s"),
        "nothing ran"
    );
}

#[test]
fn stops_waits_add_up_to_less_than_60_s() {
    let (tries, retry_wait, connect_wait) = (3, 5, 12);
    assert!(REMOTE_STOP.contains("for try in 1 2 3; do\n\tstart_master && break"));
    assert!(REMOTE_STOP.contains(&format!(
        "RETRY_WAIT=${{OO_REMOTE_RETRY_WAIT:-{retry_wait}}}\n"
    )));
    assert!(REMOTE_STOP.contains(&format!(
        "CONNECT_WAIT=${{OO_REMOTE_CONNECT_WAIT:-{connect_wait}}}\n"
    )));
    assert!(machine()
        .ssh_args(Path::new("/d"))
        .contains(&"ConnectTimeout=10".to_string()));
    assert!(
        connect_wait >= 10,
        "a try is not cut before ssh's own timeout"
    );
    assert!(tries * connect_wait + (tries - 1) * retry_wait < 60);
}

// A connection that never answers is given up after CONNECT_WAIT.
#[test]
fn a_hung_connection_counts_as_a_failed_try() {
    let env = env();
    env.set("net.down", "");
    // A master that never connects: ssh -O check never answers yes.
    let hung = env.stub.join("bin/ssh");
    let body = STUB_SSH.replace(
        "  [ -f \"$S/net.down\" ] && unreachable\n  echo \"Warning",
        "  [ -f \"$S/net.down\" ] && { sleep 30 & trap 'kill $!; exit 0' TERM; wait; exit 255; }\n  echo \"Warning",
    );
    assert_ne!(body, STUB_SSH);
    write_exe(&hung, &body);
    let started = Instant::now();
    let (code, out) = env.run(&env.stop, &[("OO_REMOTE_CONNECT_WAIT", "1")]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("could not reach build-box: no answer within 1s"),
        "{out}"
    );
    assert_eq!(env.masters(), 3);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_changed_host_key_fails_stop_at_once() {
    let env = env();
    env.deployed();
    env.set("hostkey.bad", "");
    let (code, out) = env.stop();
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(
            "could not reach build-box: the host key of build-box.local changed. If that is expected, remove its line from /Users/me/.ssh/known_hosts"
        ),
        "{out}"
    );
    assert_eq!(env.masters(), 1, "not retried");
    assert!(!env.report().contains("gone=1"));
}

#[test]
fn stop_works_in_an_absolute_folder_and_under_tilde() {
    let env = env();
    let abs = env.root.join("machine-srv");
    fs::create_dir_all(abs.join(NAME)).unwrap();
    fs::create_dir_all(abs.join(format!("{NAME}.oo"))).unwrap();
    let abs_text = abs.display().to_string();
    let (code, out) = env.run(&env.stop, &[("OO_REMOTE_FOLDER", &abs_text)]);
    assert_eq!(code, 0, "{out}");
    assert!(!abs.join(NAME).exists() && !abs.join(format!("{NAME}.oo")).exists());
    assert!(abs.is_dir());

    fs::create_dir_all(env.remote(&format!("envs/{NAME}"))).unwrap();
    let (code, out) = env.run(&env.stop, &[("OO_REMOTE_FOLDER", "~/envs")]);
    assert_eq!(code, 0, "{out}");
    assert!(!env.remote(&format!("envs/{NAME}")).exists());
    assert!(
        !env.remote("~").exists(),
        "~ is the home, not a folder named ~"
    );
}

// Nothing reaches the machine when a value is missing or could make a path
// other than the environment's own folders.
#[test]
fn stop_refuses_missing_or_unsafe_values_before_any_ssh() {
    let required = [
        "HARNESS_ENV_NAME",
        "HARNESS_ENV_FILE",
        "HARNESS_ENV_DIR",
        "OO_REMOTE_NAME",
        "OO_REMOTE_HOST",
        "OO_REMOTE_USER",
        "OO_REMOTE_PORT",
        "OO_REMOTE_KEY",
        "OO_REMOTE_FOLDER",
        "OO_REMOTE_KNOWN_HOSTS",
        "OO_REMOTE_COMPOSE_FILES",
        "OO_REMOTE_SERVICE",
        "OO_REMOTE_TARGET_PORT",
    ];
    for key in required {
        let env = env();
        env.deployed();
        let (code, out) = env.run_with(&env.stop, &[], &[key]);
        assert_eq!(code, 1, "{key}: {out}");
        assert!(out.contains(&format!("{key} is not set")), "{key}: {out}");
        assert_eq!(env.stub_file("ssh.calls"), "", "{key}");
    }
    let bad: &[(&str, &str, &str)] = &[
        ("HARNESS_ENV_NAME", "", "HARNESS_ENV_NAME is empty"),
        ("HARNESS_ENV_NAME", "..", "not an environment name"),
        ("HARNESS_ENV_NAME", "oo/../x", "not an environment name"),
        ("HARNESS_ENV_NAME", "OO-T", "not an environment name"),
        ("HARNESS_ENV_NAME", "-rf", "not an environment name"),
        ("HARNESS_ENV_NAME", "oo-t-", "not an environment name"),
        ("HARNESS_ENV_NAME", "oo t", "not an environment name"),
        ("HARNESS_ENV_NAME", "oo-\u{e9}", "not an environment name"),
        ("OO_REMOTE_HOST", "", "OO_REMOTE_HOST is empty"),
        ("OO_REMOTE_HOST", "-oProxyCommand=x", "not a host"),
        ("OO_REMOTE_HOST", "a b", "not a host"),
        ("OO_REMOTE_FOLDER", "", "OO_REMOTE_FOLDER is empty"),
        ("OO_REMOTE_FOLDER", "a b", "can only have letters"),
        ("OO_REMOTE_FOLDER", "-x", "can only have letters"),
        ("OO_REMOTE_FOLDER", "$(touch x)", "can only have letters"),
        ("OO_REMOTE_FOLDER", "it's", "can only have letters"),
        ("OO_REMOTE_PORT", "0", "not a port"),
        ("OO_REMOTE_PORT", "70000", "not a port"),
        ("OO_REMOTE_PORT", "22 -oX", "not a port"),
        (
            "OO_REMOTE_COMPOSE_FILES",
            "../compose.yaml",
            "not a compose file",
        ),
        (
            "OO_REMOTE_COMPOSE_FILES",
            "/etc/compose.yaml",
            "not a compose file",
        ),
        (
            "OO_REMOTE_KNOWN_HOSTS",
            "",
            "OO_REMOTE_KNOWN_HOSTS is empty",
        ),
    ];
    for (key, value, says) in bad {
        let env = env();
        env.deployed();
        let (code, out) = env.run(&env.stop, &[(key, value)]);
        assert_eq!(code, 1, "{key}={value}: {out}");
        assert!(out.contains(says), "{key}={value}: {out}");
        assert_eq!(env.stub_file("ssh.calls"), "", "{key}={value}");
        assert!(
            env.remote(&format!("openorchestra/{NAME}")).exists(),
            "{key}={value}"
        );
    }
}

// The script builds the same ssh options as Machine::ssh_args, from
// remote_env's values.
#[test]
fn the_scripts_ssh_options_are_machine_ssh_args() {
    let machines = [
        machine(),
        Machine {
            user: "omar".into(),
            ..machine()
        },
        Machine {
            port: Some(2222),
            ..machine()
        },
        Machine {
            key: "~/.ssh/id_ed25519".into(),
            ..machine()
        },
        Machine {
            user: "o'mar".into(),
            port: Some(22),
            key: "/keys/my key".into(),
            ..machine()
        },
    ];
    for (i, m) in machines.into_iter().enumerate() {
        for data_name in ["data", "App Data \"x\\y'"] {
            let mut env = env();
            env.machine = m.clone();
            env.data = env.root.join(data_name);
            env.set("hostkey.bad", ""); // fails at once: one try
            let (code, out) = env.stop();
            assert_eq!(code, 1, "{out}");
            let argv = env.ssh_argv();
            let first = argv.first().unwrap_or_else(|| panic!("no ssh call: {out}"));
            let want = m.ssh_args(&env.data);
            assert_eq!(
                &first[..want.len()],
                want.as_slice(),
                "machine {i}, {data_name}"
            );
            assert_eq!(
                first.last().map(String::as_str),
                Some("build-box.local"),
                "{first:?}"
            );
        }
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

/// A running start. Dropped while it still runs (a test that panicked before
/// ending it), it is ended like a tab, so no script outlives its tempdir and
/// goes on with the real ssh.
struct Start(Child);

impl std::ops::Deref for Start {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Start {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            end(&mut self.0);
        }
    }
}

/// End a start like closing its tab: HUP to its group.
fn end(child: &mut Child) {
    let group = format!("-{}", child.id());
    let _ = Command::new("kill").args(["-HUP", "--", &group]).status();
    if wait_exit(child, 5).is_none() {
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
        let _ = child.wait();
    }
}

/// Wait until start has opened the link.
fn running(env: &Env, child: &mut Child) {
    let up = wait_for(15, || {
        env.output()
            .contains("remote: the link is http://localhost:")
    });
    if !up {
        end(child);
        panic!(
            "start never opened the link:\n{}\nreport:\n{}",
            env.output(),
            env.report()
        );
    }
}

// ---- start ----------------------------------------------------------------------

#[test]
fn first_start_sends_the_worktree_and_brings_the_stack_up_detached_under_its_name() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let followed = wait_for(10, || env.output().contains("web-1  | listening on 3000"));
    end(&mut child);
    assert!(followed, "the logs are followed: {}", env.output());
    let calls = env.stub_file("docker.calls");
    assert!(
        calls.lines().any(|l| l
            == format!(
                "compose -p {NAME} -f compose.yaml -f compose.override.yaml -f ../{NAME}.oo/compose.override.yaml \
                 create --build --remove-orphans"
            )),
        "{calls}"
    );
    // Built and checked before anything starts.
    let create = calls.find(" create --build ").unwrap();
    let up = calls
        .find(&format!(
            "compose -p {NAME} -f compose.yaml -f compose.override.yaml -f ../{NAME}.oo/compose.override.yaml \
             up -d --remove-orphans"
        ))
        .expect(&calls);
    let check = calls[create..].find(" ps -a ").map(|i| create + i).unwrap();
    assert!(create < check && check < up, "{calls}");
    // up ran in the copy, after the files and the override got there.
    assert_eq!(
        env.stub_file("events"),
        format!("up ids-before=1 cwd={FOLDER}/{NAME}\n")
    );
    assert!(env.copy("app.txt").is_file() && env.copy("compose.yaml").is_file());
    assert!(env.copy("compose.override.yaml").is_file());
    for never in ["ignored.txt", ".env", "node_modules", ".git"] {
        assert!(!env.copy(never).exists(), "{never} was sent");
    }
    assert_eq!(
        fs::read_to_string(env.remote(&format!("{FOLDER}/{NAME}.oo/compose.override.yaml")))
            .unwrap(),
        plan().override_yaml
    );
    assert!(
        env.report()
            .starts_with(&format!("id={NAME}@build-box.local\n")),
        "{}",
        env.report()
    );
}

#[test]
fn the_link_forwards_to_the_port_compose_reports() {
    let env = env();
    env.set_docker("port", "127.0.0.1:41999\n");
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&mut child);
    assert_eq!(
        env.forwards(),
        format!("forward localhost:{}:127.0.0.1:41999\n", env.port)
    );
    assert!(
        env.stub_file("docker.calls")
            .contains(&format!("compose -p {NAME} -f compose.yaml")),
        "port asked of the project"
    );
    assert!(env.stub_file("docker.calls").contains(" port web 3000"));
}

#[test]
fn edits_and_deletions_reach_the_copy_and_ignored_files_stay() {
    let env = env();
    fs::write(env.wt.join("gone.txt"), "bye\n").unwrap();
    fs::create_dir_all(env.wt.join("sub/deeper")).unwrap();
    fs::write(env.wt.join("sub/deeper/inner.txt"), "in\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let first = env.copy("gone.txt").is_file() && env.copy("sub/deeper/inner.txt").is_file();
    // What the stack makes in the copy itself survives syncs.
    fs::create_dir_all(env.copy("node_modules")).unwrap();
    fs::write(env.copy("node_modules/theirs.js"), "x\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v2\n").unwrap();
    fs::write(env.wt.join("ignored.txt"), "still local\n").unwrap();
    fs::remove_file(env.wt.join("gone.txt")).unwrap();
    fs::remove_dir_all(env.wt.join("sub")).unwrap();
    let synced = wait_for(10, || {
        fs::read_to_string(env.copy("app.txt")).ok().as_deref() == Some("v2\n")
            && !env.copy("gone.txt").exists()
            && !env.copy("sub").exists()
    });
    end(&mut child);
    assert!(first, "{}", env.output());
    assert!(synced, "{}", env.output());
    assert!(env.copy("node_modules/theirs.js").is_file());
    assert!(!env.copy("ignored.txt").exists() && !env.copy(".env").exists());
}

#[test]
fn a_repository_inside_the_worktree_is_sent_by_its_own_ignore_rules() {
    let env = env();
    // An embedded repository (git lists it whole) and one nested in it.
    let inner = env.wt.join("inner");
    fs::create_dir_all(inner.join("deep/lib")).unwrap();
    git(&inner, &["init", "-q"]);
    fs::write(inner.join(".gitignore"), "secret.txt\nbuild/\n").unwrap();
    fs::write(inner.join("code.txt"), "code\n").unwrap();
    fs::write(inner.join("secret.txt"), "token\n").unwrap();
    fs::create_dir_all(inner.join("build")).unwrap();
    fs::write(inner.join("build/out.bin"), "out\n").unwrap();
    git(&inner.join("deep"), &["init", "-q"]);
    // A .git that is no repository (a moved submodule) is listed as a file.
    fs::create_dir_all(env.wt.join("moved")).unwrap();
    fs::write(env.wt.join("moved/.git"), "gitdir: /nonexistent/oo-test\n").unwrap();
    fs::write(env.wt.join("moved/file.txt"), "x\n").unwrap();
    fs::write(inner.join("deep/.gitignore"), "*.key\n").unwrap();
    fs::write(inner.join("deep/lib/a.txt"), "a\n").unwrap();
    fs::write(inner.join("deep/lib/id.key"), "key\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&mut child);
    for sent in [
        "inner/.gitignore",
        "inner/code.txt",
        "inner/deep/lib/a.txt",
        "moved/file.txt",
    ] {
        assert!(env.copy(sent).is_file(), "{sent} not sent\n{}", env.output());
    }
    for kept in [
        "inner/secret.txt",
        "inner/build",
        "inner/.git",
        "inner/deep/.git",
        "inner/deep/lib/id.key",
        "moved/.git",
    ] {
        assert!(!env.copy(kept).exists(), "{kept} was sent");
    }
}

#[test]
fn a_repository_inside_that_git_cannot_list_sends_nothing() {
    let env = env();
    // Its index is not one git reads. Listing the rest without it would
    // delete its files on the machine.
    let broken = env.wt.join("broken");
    fs::create_dir_all(&broken).unwrap();
    git(&broken, &["init", "-q"]);
    fs::write(broken.join("file.txt"), "x\n").unwrap();
    fs::write(broken.join(".git/index"), "not an index").unwrap();
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report()
            .contains("note=could not send the worktree: git could not list the files: "),
        "{}",
        env.report()
    );
    assert!(!env.copy("app.txt").exists());
}

#[test]
fn a_deletion_the_machine_refuses_shows_stale_until_it_goes() {
    let env = env();
    fs::create_dir_all(env.wt.join("locked")).unwrap();
    fs::write(env.wt.join("locked/old.txt"), "old\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    // A folder the sync no longer sends (rsync would set its mode back),
    // whose file rm cannot delete.
    let locked = env.copy("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_dir_all(env.wt.join("locked")).unwrap();
    // The copy still has the file: it is not current.
    let stale = wait_for(10, || env.report().contains("stale=1"));
    let still_there = env.copy("locked/old.txt").is_file();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    // The retry deletes it, with no edit needed.
    let fresh = wait_for(10, || {
        !env.copy("locked/old.txt").exists() && env.report().contains("stale=0")
    });
    end(&mut child);
    assert!(stale && still_there, "{}\n{}", env.report(), env.output());
    assert!(fresh, "{}\n{}", env.report(), env.output());
}

#[test]
fn an_edit_that_cannot_be_sent_shows_stale_until_it_is() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set("rsync.fail", "");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "v3\n").unwrap();
    let stale = wait_for(10, || env.report().contains("stale=1"));
    env.unset("rsync.fail");
    let fresh = wait_for(10, || env.report().contains("stale=0"));
    end(&mut child);
    assert!(stale, "{}", env.report());
    assert!(fresh, "{}", env.report());
    let r = env.report();
    assert!(
        r.find("stale=1").unwrap() < r.find("stale=0").unwrap(),
        "{r}"
    );
}

#[test]
fn a_port_published_off_the_machines_loopback_fails_the_start_and_takes_the_stack_down() {
    let env = env();
    env.set("publish.extra", "db 0.0.0.0:5432->5432\ndb :::5432->5432\n");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    let note = "service db publishes port 5432 on build-box's network. openOrchestra keeps environments private: remove that port.";
    assert!(
        env.report().ends_with(&format!("note={note}\n")),
        "{}",
        env.report()
    );
    assert!(
        env.stub_file("docker.calls")
            .contains("down --remove-orphans"),
        "{}",
        env.stub_file("docker.calls")
    );
    assert!(
        env.docker("containers").trim().is_empty(),
        "the stack is down"
    );
    assert!(
        env.docker("volumes").contains(NAME),
        "its volumes stay for Stop"
    );
    assert_eq!(env.forwards(), "", "no link");
    assert_eq!(env.up_calls(), 0, "refused before anything started");
}

#[test]
fn a_service_on_the_host_network_fails_the_start_before_it_starts() {
    // From a file the app did not read (an include:), so only the machine
    // knows.
    let env = env();
    env.set("net.host", "db\n");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().ends_with(
            "note=service db uses the host network, which would expose it on build-box. openOrchestra keeps environments private: remove network_mode: host.\n"
        ),
        "{}",
        env.report()
    );
    assert_eq!(env.up_calls(), 0, "nothing started");
    assert!(
        env.docker("containers").trim().is_empty(),
        "the created stack is removed"
    );
    assert_eq!(env.forwards(), "", "no link");
}

#[test]
fn a_create_that_fails_fails_the_start_before_up() {
    let env = env();
    env.set("create.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().ends_with(
            "note=docker compose create failed on build-box: failed to solve: process did not complete successfully\n"
        ),
        "{}",
        env.report()
    );
    assert_eq!(env.up_calls(), 0);
}

#[test]
fn a_publisher_check_that_cannot_run_takes_the_stack_down() {
    let env = env();
    env.set("ps.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().contains(
            "note=could not check the ports the stack publishes on build-box: compose ps failed"
        ),
        "{}",
        env.report()
    );
    assert!(env.docker("containers").trim().is_empty());
}

#[test]
fn the_linked_service_stopping_ends_start_with_a_note() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    env.set_docker(
        "containers",
        &format!("{NAME} web exited 137\n{NAME} db running 0\n"),
    );
    let code = wait_exit(&mut child, 10);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(1), "{}", env.output());
    assert!(
        env.report()
            .ends_with("note=the linked service web stopped (status 137)\n"),
        "{}",
        env.report()
    );
    assert!(
        !env.stub_file("docker.calls").contains(" down"),
        "the stack is left for Start or Stop"
    );
}

#[test]
fn hup_leaves_the_stack_running_and_closes_the_connection() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&mut child);
    assert!(
        !env.stub.join("master.pid").exists(),
        "the connection is closed"
    );
    assert!(env
        .docker("containers")
        .contains(&format!("{NAME} web running")));
    assert!(!env.stub_file("docker.calls").contains(" down"));
    let ctl = fs::read_to_string(env.state.join("remote-ctl")).unwrap();
    assert!(
        !Path::new(ctl.trim()).exists(),
        "its control folder is gone"
    );
}

#[test]
fn kill_9_of_start_closes_the_connection() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let _ = Command::new("kill")
        .args(["-KILL", &child.id().to_string()])
        .status();
    let _ = child.wait();
    let closed = wait_for(5, || !env.stub.join("master.pid").exists());
    end(&mut child);
    assert!(closed, "the watchdog closed the SSH master");
}

// Start (or Redeploy) on a stack that is there brings it up in place: the
// same project and volumes, nothing taken down first.
#[test]
fn a_start_on_a_stack_that_is_there_brings_it_up_in_place() {
    let env = env();
    env.deployed();
    fs::write(&env.report, format!("id={NAME}@build-box.local\n")).unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    end(&mut child);
    assert_eq!(env.up_calls(), 1);
    assert!(!env.stub_file("docker.calls").contains(" down"));
    assert!(env.docker("volumes").contains(&format!("{NAME}_data")));
}

#[test]
fn start_on_an_unreachable_machine_fails_after_three_tries() {
    let env = env();
    env.set("net.down", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(env.masters(), 3);
    assert_eq!(
        env.report(),
        "note=could not reach build-box: ssh: connect to host build-box.local port 22: Operation timed out\n"
    );
}

#[test]
fn a_changed_host_key_fails_start_at_once() {
    let env = env();
    env.set("hostkey.bad", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(env.masters(), 1);
    assert!(
        env.report()
            .contains("note=could not reach build-box: the host key of build-box.local changed."),
        "{}",
        env.report()
    );
    assert!(!env.report().contains("id="), "nothing was made");
}

#[test]
fn start_refuses_missing_or_unsafe_values_before_any_ssh() {
    for key in [
        "OO_REMOTE_HOST",
        "OO_REMOTE_FOLDER",
        "OO_REMOTE_SERVICE",
        "OO_REMOTE_TARGET_PORT",
        "HARNESS_ENV_NAME",
    ] {
        let env = env();
        let (code, out) = env.run_with(&env.start, &[], &[key]);
        assert_eq!(code, 1, "{key}: {out}");
        assert!(
            env.report().contains(&format!("note={key} is not set")),
            "{key}: {}",
            env.report()
        );
        assert_eq!(env.stub_file("ssh.calls"), "", "{key}");
    }
    let bad: &[(&str, &str, &str)] = &[
        ("HARNESS_ENV_NAME", "../x", "not an environment name"),
        ("OO_REMOTE_FOLDER", "a b", "can only have letters"),
        ("OO_REMOTE_SERVICE", "", "not a compose service"),
        ("OO_REMOTE_SERVICE", "web db", "not a compose service"),
        (
            "OO_REMOTE_TARGET_PORT",
            "x",
            "OO_REMOTE_TARGET_PORT is not a port",
        ),
        ("HARNESS_ENV_PORT", "0", "HARNESS_ENV_PORT is not a port"),
        (
            "OO_REMOTE_COMPOSE_FILES",
            "",
            "OO_REMOTE_COMPOSE_FILES is empty",
        ),
    ];
    for (key, value, says) in bad {
        let env = env();
        let (code, out) = env.run(&env.start, &[(key, value)]);
        assert_eq!(code, 1, "{key}={value}: {out}");
        assert!(out.contains(says), "{key}={value}: {out}");
        assert_eq!(env.stub_file("ssh.calls"), "", "{key}={value}");
    }
    let env = env();
    fs::remove_file(env.state.join("compose.override.yaml")).unwrap();
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("compose.override.yaml is missing"), "{out}");
    assert_eq!(env.stub_file("ssh.calls"), "");
}

#[test]
fn a_machine_without_rsync_or_compose_says_so() {
    let env = env();
    // The "machine" shares this PATH: hide docker's compose plugin.
    let body = STUB_DOCKER.replace(
        "  version)\n",
        "  version) echo \"docker: 'compose' is not a docker command.\" >&2; exit 1 ;;\n  xversion)\n",
    );
    write_exe(&env.stub.join("bin/docker"), &body);
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report()
            .ends_with("note=docker compose not found on build-box\n"),
        "{}",
        env.report()
    );
    // Nothing was made on the machine, so the environment ends Failed.
    assert!(!env.report().contains("id="), "{}", env.report());
    assert!(env.nothing_on_the_machine(), "{out}");
}

// Stop runs while start still runs in its tab: start stands down, and its
// sync never makes the copy again.
#[test]
fn start_stands_down_while_stop_removes_the_stack() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let (code, out) = env.stop();
    assert_eq!(code, 0, "{out}");
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "after stop\n").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    let alive = child.try_wait().unwrap().is_none();
    end(&mut child);
    assert!(alive, "start waits for the app to end it: {}", env.output());
    assert!(env.nothing_on_the_machine(), "{}", env.output());
    assert!(!env.report().contains("linked service"), "{}", env.report());
    assert_eq!(env.up_calls(), 1);
}

/// The code between a script's shared-code markers.
fn shared_code(script: &str) -> &str {
    let from = script
        .find("# ---- Shared with remote-")
        .expect("start marker");
    let from = script[from..].find('\n').unwrap() + from + 1;
    let to = script
        .find("# ---- End of the shared code")
        .expect("end marker");
    &script[from..to]
}

#[test]
fn start_and_stop_share_the_settings_ssh_check_and_removal_code() {
    let shared = shared_code(REMOTE_STOP);
    assert_eq!(shared_code(REMOTE_START), shared);
    for part in [
        "check_settings()",
        "ssh_options()",
        "make_wrappers()",
        "left_script()",
        "what_is_left()",
        "removal_script()",
        "remove_leftovers()",
    ] {
        assert!(shared.contains(part), "{part} is shared");
    }
}

// ---- losing the connection ------------------------------------------------------

/// Cut the connection: the machine stops answering and the master dies.
/// Returns once start reports disconnected=1.
fn drop_connection(env: &Env, child: &mut Child) {
    env.set("net.down", "");
    let master = env.stub_file("master.pid");
    let _ = Command::new("kill").arg(master.trim()).status();
    let seen = wait_for(10, || env.report().contains("disconnected=1"));
    if !seen {
        end(child);
        panic!("no disconnected=1:\n{}\n{}", env.report(), env.output());
    }
}

/// The reconnect attempts start reported.
fn attempts(env: &Env) -> usize {
    env.report()
        .lines()
        .filter(|l| l.starts_with("note=lost the connection to build-box; retrying (attempt "))
        .count()
}

fn last_value(report: &str, key: &str) -> Option<String> {
    report
        .lines()
        .filter_map(|l| l.strip_prefix(&format!("{key}=")))
        .next_back()
        .map(str::to_string)
}

#[test]
fn a_dropped_connection_shows_disconnected_and_a_running_stack_is_followed_again() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    let retried = wait_for(10, || attempts(&env) >= 2);
    // Edits wait for the connection, and show stale meanwhile.
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(env.wt.join("app.txt"), "while away\n").unwrap();
    let stale = wait_for(10, || env.report().contains("stale=1"));
    env.unset("net.down");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    let synced = wait_for(10, || {
        fs::read_to_string(env.copy("app.txt")).ok().as_deref() == Some("while away\n")
            && last_value(&env.report(), "stale").as_deref() == Some("0")
    });
    let alive = child.try_wait().unwrap().is_none();
    end(&mut child);
    let report = env.report();
    assert!(retried, "{report}");
    assert!(stale, "{report}");
    assert!(back, "{report}\n{}", env.output());
    assert!(synced, "{report}\n{}", env.output());
    assert!(alive, "{}", env.output());
    assert!(
        report.contains("note=lost the connection to build-box; retrying (attempt 1)\n"),
        "{report}"
    );
    assert_eq!(
        last_value(&report, "note").as_deref(),
        Some(""),
        "the note is cleared: {report}"
    );
    assert!(!report.contains("gone=1"));
    assert_eq!(env.up_calls(), 1, "nothing was restarted");
    assert!(!env.stub_file("docker.calls").contains(" down"));
    let fwd = format!("forward localhost:{}:127.0.0.1:32768\n", env.port);
    assert_eq!(
        env.forwards(),
        format!("{fwd}{fwd}"),
        "the link is opened again"
    );
}

#[test]
fn a_stack_that_stopped_while_disconnected_ends_start_left_running() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set_docker(
        "containers",
        &format!("{NAME} web exited 0\n{NAME} db exited 0\n"),
    );
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(1), "{}", env.output());
    let report = env.report();
    assert!(
        report
            .ends_with("disconnected=0\nnote=the stack stopped on build-box while disconnected\n"),
        "{report}"
    );
    assert!(!report.contains("gone=1"));
    assert!(
        report.contains(&format!("id={NAME}@build-box.local")),
        "Left running: {report}"
    );
    assert!(
        env.docker("containers").contains("web exited"),
        "the stack is left for Start or Stop"
    );
}

#[test]
fn nothing_left_after_a_drop_is_ended() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    for f in ["containers", "volumes", "networks", "publishers"] {
        env.set_docker(f, "");
    }
    fs::remove_dir_all(env.remote(&format!("{FOLDER}/{NAME}"))).unwrap();
    fs::remove_dir_all(env.remote(&format!("{FOLDER}/{NAME}.oo"))).unwrap();
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(0), "{}", env.output());
    // Ended, without the retrying note or stale.
    assert!(
        env.report().ends_with(&format!(
            "disconnected=0\nstale=0\nnote=nothing of {NAME} was left on build-box\nid=\ngone=1\n"
        )),
        "{}",
        env.report()
    );
    assert!(env.nothing_on_the_machine(), "the copy was not made again");
}

#[test]
fn leftovers_after_a_drop_are_removed_then_ended() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    // The project is gone (down without -v), its volume and folders stay.
    env.set_docker("containers", "");
    env.set_docker("networks", "");
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(0), "{}", env.output());
    assert!(env.report().ends_with("gone=1\n"), "{}", env.report());
    assert!(env.nothing_on_the_machine(), "{}", env.output());
    let calls = env.stub_file("docker.calls");
    let lines: Vec<&str> = calls.lines().collect();
    let removal = lines
        .iter()
        .position(|l| l.contains(" down -v --rmi local"))
        .expect("removal");
    let check = lines
        .iter()
        .rposition(|l| *l == format!("compose ls -a -q --filter name=^{NAME}$"))
        .unwrap();
    assert!(removal < check, "checked again after removing: {calls}");
}

#[test]
fn leftovers_that_cannot_be_removed_after_a_drop_fail_without_gone() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set_docker("containers", "");
    env.set("down.fail", "");
    env.set("volume-rm.fail", "");
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(1), "{}", env.output());
    let report = env.report();
    assert!(!report.contains("gone=1"), "{report}");
    assert!(
        report.ends_with(&format!(
            "disconnected=0\nnote=could not remove what is left of {NAME} on build-box: could not remove volume {NAME}_data\n"
        )),
        "{report}"
    );
}

// docker does not answer on the machine: that tells nothing, so start stays
// Disconnected and keeps trying, then carries on once it can tell.
#[test]
fn a_check_that_cannot_run_after_a_drop_never_reports_gone() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set("docker.fail", "");
    let before = attempts(&env);
    env.unset("net.down");
    let kept_trying = wait_for(10, || attempts(&env) >= before + 2);
    let still = child.try_wait().unwrap().is_none();
    let report = env.report();
    env.unset("docker.fail");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    end(&mut child);
    assert!(kept_trying, "{report}\n{}", env.output());
    assert!(still, "{}", env.output());
    assert!(!report.contains("gone=1"), "{report}");
    assert_eq!(
        last_value(&report, "disconnected").as_deref(),
        Some("1"),
        "{report}"
    );
    assert!(
        env.output()
            .contains("could not check build-box: Cannot connect to the Docker daemon"),
        "{}",
        env.output()
    );
    assert!(back, "{}\n{}", env.report(), env.output());
    assert!(!env.report().contains("gone=1"));
}

#[test]
fn a_changed_host_key_after_a_drop_ends_start() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set("hostkey.bad", "");
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(1), "{}", env.output());
    let report = env.report();
    assert!(
        report.ends_with(
            "disconnected=0\nnote=could not reach build-box: the host key of build-box.local changed. If that is expected, remove its line from /Users/me/.ssh/known_hosts\n"
        ),
        "{report}"
    );
    assert!(!report.contains("gone=1"));
}

// A Start whose record carries an id (Left running) on an unreachable
// machine shows Disconnected and keeps trying, then brings the stack up in
// place.
#[test]
fn a_start_that_carries_an_id_waits_disconnected_for_the_machine() {
    let env = env();
    env.deployed();
    fs::write(&env.report, format!("id={NAME}@build-box.local\n")).unwrap();
    env.set("net.down", "");
    let mut child = env.spawn_start(&[]);
    let waiting = wait_for(10, || attempts(&env) >= 2);
    let alive = child.try_wait().unwrap().is_none();
    env.unset("net.down");
    running(&env, &mut child);
    end(&mut child);
    let report = env.report();
    assert!(waiting && alive, "{report}\n{}", env.output());
    assert!(report.contains("disconnected=1\n"), "{report}");
    assert_eq!(
        last_value(&report, "disconnected").as_deref(),
        Some("0"),
        "{report}"
    );
    assert_eq!(env.up_calls(), 1, "brought up in place");
    assert!(!env.stub_file("docker.calls").contains(" down"));
}

// The machine's port changed while away (the stack was brought up again
// there): the link follows it.
#[test]
fn the_link_follows_a_port_that_changed_while_disconnected() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set_docker("port", "127.0.0.1:40111\n");
    env.unset("net.down");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    end(&mut child);
    assert!(back, "{}", env.report());
    assert_eq!(
        env.forwards(),
        format!(
            "forward localhost:{p}:127.0.0.1:32768\nforward localhost:{p}:127.0.0.1:40111\n",
            p = env.port
        )
    );
}

// A linked container that Docker is restarting (restart: always after a
// reboot) counts as running, in the reconnect check as in the main loop.
#[test]
fn a_restarting_linked_service_after_a_drop_counts_as_running() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set_docker(
        "containers",
        &format!("{NAME} web restarting 1\n{NAME} db running 0\n"),
    );
    env.unset("net.down");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    let alive = child.try_wait().unwrap().is_none();
    end(&mut child);
    assert!(back && alive, "{}\n{}", env.report(), env.output());
    assert!(!env.report().contains("stopped on build-box"));
}

const REMOTE_PATH: &str = r#"PATH="$PATH:/usr/local/bin:/opt/homebrew/bin""#;

// Every bash script sent to the machine, and rsync's side, starts by adding
// Docker Desktop's and Homebrew's folders to a non-login PATH (a Mac host).
// Settings' Test connection uses the same line.
#[test]
fn every_remote_script_starts_by_extending_path() {
    let env = env();
    fs::write(env.wt.join("gone.txt"), "bye\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_file(env.wt.join("gone.txt")).unwrap();
    let deleted = wait_for(10, || !env.copy("gone.txt").exists());
    drop_connection(&env, &mut child);
    env.unset("net.down");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    end(&mut child);
    let (code, out) = env.stop();
    assert!(deleted && back, "{}\n{}", env.report(), env.output());
    assert_eq!(code, 0, "{out}");
    let firsts = env.stub_file("first-lines");
    // prepare, up, ps, port, logs, the deletion, status, the check (start
    // and stop) and the removal.
    assert!(firsts.lines().count() >= 10, "{firsts}");
    for line in firsts.lines() {
        assert_eq!(line, REMOTE_PATH);
    }
    let commands = env.stub_file("commands");
    assert!(commands.lines().count() >= 2, "rsync ran: {commands}");
    let rsync_side = format!("bash -c '{REMOTE_PATH}\ncd ");
    for cmd in commands.split("bash -c '").skip(1) {
        let cmd = format!("bash -c '{cmd}");
        assert!(cmd.starts_with(&rsync_side), "{cmd:?}");
        assert!(cmd.contains("&& exec rsync --server"), "{cmd}");
    }
    for script in [REMOTE_START, REMOTE_STOP] {
        assert!(script.contains(&format!("printf '%s\\n' '{REMOTE_PATH}'")));
    }
}

// ---- review fixes -------------------------------------------------------------

#[test]
fn a_binding_off_loopback_on_a_container_that_is_not_running_fails_the_start() {
    // ps -a shows no publishers for these; their configured bindings do.
    for (extra, port) in [
        ("side restarting :8080->80/tcp\n", "8080"),
        ("side exited 0.0.0.0:->81/tcp\n", "81"),
    ] {
        let env = env();
        env.set("bind.extra", extra);
        let (code, out) = env.run(&env.start, &[]);
        assert_eq!(code, 1, "{out}");
        let note = format!(
            "note=service side publishes port {port} on build-box's network. openOrchestra keeps environments private: remove that port.\n"
        );
        assert!(env.report().ends_with(&note), "{}", env.report());
        assert!(
            env.docker("containers").trim().is_empty(),
            "the stack is down"
        );
        assert_eq!(env.forwards(), "", "no link");
    }
}

#[test]
fn a_deleted_path_named_like_the_end_marker_runs_nothing() {
    let env = env();
    fs::write(env.wt.join("OO_REMOTE_DELETED_END"), "x\n").unwrap();
    fs::write(env.wt.join("touch injected"), "x\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    assert!(env.copy("touch injected").is_file());
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_file(env.wt.join("OO_REMOTE_DELETED_END")).unwrap();
    fs::remove_file(env.wt.join("touch injected")).unwrap();
    let gone = wait_for(10, || {
        !env.copy("OO_REMOTE_DELETED_END").exists() && !env.copy("touch injected").exists()
    });
    end(&mut child);
    assert!(gone, "{}", env.output());
    assert!(!env.copy("injected").exists(), "a path ran as a command");
}

#[test]
fn a_deletion_through_a_folder_that_became_a_symlink_is_skipped() {
    let env = env();
    fs::create_dir_all(env.wt.join("a")).unwrap();
    fs::write(env.wt.join("a/b"), "sent\n").unwrap();
    let outside = env.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("b"), "keep\n").unwrap();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    assert!(env.copy("a/b").is_file());
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_dir_all(env.wt.join("a")).unwrap();
    std::os::unix::fs::symlink(&outside, env.wt.join("a")).unwrap();
    // The copy as a GNU rsync --force leaves it (macOS's openrsync refuses
    // to replace a folder that is not empty), before the deletions run.
    fs::remove_dir_all(env.copy("a")).unwrap();
    std::os::unix::fs::symlink(&outside, env.copy("a")).unwrap();
    let manifest = env.state.join("remote-sent");
    let synced = wait_for(10, || {
        fs::symlink_metadata(env.copy("a")).is_ok_and(|m| m.file_type().is_symlink())
            && fs::read_to_string(&manifest).is_ok_and(|m| !m.lines().any(|l| l == "a/b"))
    });
    end(&mut child);
    assert!(synced, "{}", env.output());
    assert!(outside.join("b").is_file(), "deleted outside the copy");
}

#[test]
fn the_linked_service_runs_while_any_of_its_containers_does_and_one_offs_do_not_count() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    // A newer exited one-off and an exited scaled container come first.
    env.set_docker(
        "containers",
        &format!(
            "{NAME} web exited 1 {NAME}-web-run-1 True\n{NAME} web exited 0 {NAME}-web-2\n\
             {NAME} web running 0\n{NAME} db running 0\n"
        ),
    );
    std::thread::sleep(Duration::from_millis(2500));
    let alive = child.try_wait().unwrap().is_none();
    // Only a one-off of web runs now: the service stopped.
    env.set_docker(
        "containers",
        &format!("{NAME} web running 0 {NAME}-web-run-1 True\n{NAME} web exited 3\n{NAME} db running 0\n"),
    );
    let code = wait_exit(&mut child, 10);
    assert!(alive, "{}\n{}", env.report(), env.output());
    assert_eq!(code, Some(1), "{}", env.output());
    assert!(
        env.report()
            .ends_with("note=the linked service web stopped (status 3)\n"),
        "{}",
        env.report()
    );
}

#[test]
fn a_running_one_off_after_a_drop_is_not_the_service() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    drop_connection(&env, &mut child);
    env.set_docker(
        "containers",
        &format!("{NAME} web running 0 {NAME}-web-run-1 True\n{NAME} web exited 0\n"),
    );
    env.unset("net.down");
    let code = wait_exit(&mut child, 15);
    assert_eq!(code, Some(1), "{}", env.output());
    assert!(
        env.report()
            .ends_with("note=the stack stopped on build-box while disconnected\n"),
        "{}",
        env.report()
    );
}

#[test]
fn a_hung_docker_does_not_hide_a_drop() {
    let env = env();
    let mut child = env.spawn_start(&[("OO_REMOTE_CALL_LIMIT", "3")]);
    running(&env, &mut child);
    env.set("docker.hang", "");
    // The main loop is now in a call that gets no answer.
    std::thread::sleep(Duration::from_millis(1500));
    drop_connection(&env, &mut child);
    env.unset("docker.hang");
    env.unset("net.down");
    let back = wait_for(15, || {
        last_value(&env.report(), "disconnected").as_deref() == Some("0")
    });
    let alive = child.try_wait().unwrap().is_none();
    end(&mut child);
    assert!(back && alive, "{}\n{}", env.report(), env.output());
}

#[test]
fn only_a_control_folder_right_in_tmp_is_removed() {
    let env = env();
    env.set("hostkey.bad", "");
    let keep = tempfile::Builder::new()
        .prefix("oo-remote.")
        .tempdir_in("/tmp")
        .unwrap();
    let sub = keep.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    let ctl = env.state.join("remote-ctl");
    fs::write(&ctl, format!("{}\n", sub.display())).unwrap();
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(sub.is_dir(), "a path below a control folder was removed");
    // The last run's own folder goes.
    let old = tempfile::Builder::new()
        .prefix("oo-remote.")
        .tempdir_in("/tmp")
        .unwrap();
    fs::write(&ctl, format!("{}\n", old.path().display())).unwrap();
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(!old.path().exists());
}

#[test]
fn a_start_dropped_while_running_is_ended_with_its_group() {
    let env = env();
    let mut child = env.spawn_start(&[]);
    running(&env, &mut child);
    let group = format!("-{}", child.id());
    drop(child);
    let gone = wait_for(5, || {
        !Command::new("kill")
            .args(["-0", "--", &group])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    });
    assert!(gone, "the start's group outlived it");
}

// ---- final review fixes -------------------------------------------------------

const UP_FAILED: &str =
    "docker compose up failed on build-box: dependency failed to start: container oo-t-web-web-1 is unhealthy";
const DB_OPEN: &str = "service db publishes port 5432 on build-box's network. openOrchestra keeps environments private: remove that port.";

#[test]
fn an_up_that_fails_still_checks_the_ports_and_takes_an_open_stack_down() {
    let env = env();
    env.set("up.partial", "");
    env.set("late", "");
    env.set("publish.extra", "db 0.0.0.0:5432->5432\n");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report()
            .ends_with(&format!("note={UP_FAILED}; {DB_OPEN}\n")),
        "{}",
        env.report()
    );
    assert!(env
        .stub_file("docker.calls")
        .contains("down --remove-orphans"));
    assert!(
        env.docker("containers").trim().is_empty(),
        "the stack is down"
    );
    assert_eq!(env.forwards(), "", "no link");
}

#[test]
fn an_up_that_fails_and_a_check_that_cannot_run_takes_the_stack_down() {
    let env = env();
    env.set("up.partial", "");
    env.set("late", "");
    env.set("ps.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().ends_with(&format!(
            "note={UP_FAILED}; could not check the ports the stack publishes on build-box: compose ps failed\n"
        )),
        "{}",
        env.report()
    );
    assert!(
        env.docker("containers").trim().is_empty(),
        "the stack is down"
    );
}

#[test]
fn an_up_that_fails_with_only_private_ports_leaves_the_stack_for_stop() {
    let env = env();
    env.set("up.partial", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().ends_with(&format!("note={UP_FAILED}\n")),
        "{}",
        env.report()
    );
    assert!(!env.stub_file("docker.calls").contains(" down"));
    assert!(env.docker("containers").contains("web running"));
}

#[test]
fn a_stack_that_cannot_be_taken_down_says_it_may_still_be_up() {
    let env = env();
    env.set("publish.extra", "db 0.0.0.0:5432->5432\n");
    env.set("down.fail", "");
    let (code, out) = env.run(&env.start, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(
        env.report().ends_with(&format!(
            "note={DB_OPEN} The stack may still be up on build-box: Stop removes it.\n"
        )),
        "{}",
        env.report()
    );
}

#[test]
fn a_docker_that_stops_answering_after_up_ends_the_start_all_the_same() {
    let env = env();
    env.set("up.hangs", "");
    let mut child = env.spawn_start(&[("OO_REMOTE_CALL_LIMIT", "2")]);
    // The check gets no answer, nor does the down after it: both give up.
    let code = wait_exit(&mut child, 20);
    env.unset("docker.hang");
    if code.is_none() {
        end(&mut child);
    }
    assert_eq!(code, Some(1), "{}", env.output());
    assert!(
        env.report().ends_with(
            "note=could not check the ports the stack publishes on build-box: no answer from build-box in 2s. The stack may still be up on build-box: Stop removes it.\n"
        ),
        "{}",
        env.report()
    );
}

#[test]
fn a_compose_older_than_2_24_4_fails_before_up() {
    for (has, shown) in [("2.20.2", "2.20.2"), ("v2.24.3-desktop.1", "2.24.3")] {
        let env = env();
        env.set("compose.version", has);
        let (code, out) = env.run(&env.start, &[]);
        assert_eq!(code, 1, "{out}");
        assert!(
            env.report().ends_with(&format!(
                "note=Docker Compose {shown} is too old: 2.24.4 or later is needed\n"
            )),
            "{}",
            env.report()
        );
        assert!(!env.stub_file("docker.calls").contains(" up "), "{has}");
        assert!(!env.report().contains("id="), "{}", env.report());
        assert!(env.nothing_on_the_machine(), "{out}");
    }
}

/// A function of the start script, by name.
fn start_function(name: &str) -> String {
    let from = REMOTE_START
        .find(&format!("\n{name}() {{\n"))
        .unwrap_or_else(|| panic!("no {name}"));
    let body = &REMOTE_START[from + 1..];
    body[..body.find("\n}\n").unwrap() + 3].to_string()
}

// The same reading as Settings' compose_version and compose_new_enough
// (crates/harness-app/src/workspace/environments_machine.rs).
#[test]
fn the_start_reads_the_compose_version_as_settings_does() {
    let functions = start_function("compose_version") + &start_function("compose_new_enough");
    for (text, want) in [
        ("v2.29.1", "2.29.1 new"),
        ("2.29.1-desktop.1", "2.29.1 new"),
        ("2.24.4+ds1-0ubuntu1", "2.24.4 new"),
        ("Docker Compose version v2.20.2", "2.20.2 old"),
        ("2.24.3", "2.24.3 old"),
        ("2.24.4", "2.24.4 new"),
        ("2.25", "2.25.0 new"),
        ("3", "3.0.0 new"),
        ("1.29.2", "1.29.2 old"),
        ("v2.024.04", "2.24.4 new"),
        ("junk", "none"),
        ("", "none"),
    ] {
        let out = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!(
                "{functions}\nif v=$(compose_version \"$1\"); then \
                 if compose_new_enough \"$v\"; then echo \"$v new\"; else echo \"$v old\"; fi; \
                 else echo none; fi"
            ))
            .args(["-", text])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            want,
            "{text:?}"
        );
    }
}
