//! Integration tests for the status watcher, using real files in tempdirs and
//! the same atomic write strategy (temp file + rename) as the pi extension.

use std::fs;
use std::path::Path;
use std::time::Duration;

use status_watch::{status_path, AgentState, StatusEvent, StatusWatcher};

const RECV: Duration = Duration::from_secs(10);
/// Window in which we assert that *no* event arrives.
const QUIET: Duration = Duration::from_millis(400);

fn status_json(state: &str) -> String {
    format!(
        r#"{{"state": "{state}", "timestamp": "2026-07-19T12:00:00.000Z", "sessionFile": "/tmp/s.jsonl"}}"#
    )
}

/// Write the way the pi extension does: temp file in `.harness/` + rename.
fn write_atomic(root: &Path, content: &str) {
    write_atomic_file(&status_path(root, None), content);
}

fn write_atomic_file(file: &Path, content: &str) {
    let dir = file.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let tmp = dir.join(".status-test.tmp");
    fs::write(&tmp, content).unwrap();
    fs::rename(&tmp, file).unwrap();
}

fn expect_state(rx: &crossbeam_channel::Receiver<StatusEvent>, state: AgentState) -> StatusEvent {
    let event = rx.recv_timeout(RECV).expect("expected a status event");
    assert_eq!(event.status.state, state, "unexpected state in {event:?}");
    event
}

#[test]
fn missing_file_reports_unknown_on_watch() {
    let dir = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();

    let event = expect_state(&rx, AgentState::Unknown);
    assert_eq!(event.worktree_root, dir.path());
    assert_eq!(event.status.timestamp, None);
    assert_eq!(event.status.session_file, None);
}

#[test]
fn a_tagged_mirror_retires_an_earlier_untagged_running_status() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_atomic(root, r#"{"state":"running","agent":"codex"}"#);

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    let event = expect_state(&rx, AgentState::Running);
    assert_eq!(event.tab_id, None);

    let running = r#"{"state":"running","agent":"codex","tabId":7}"#;
    write_atomic_file(&status_path(root, Some(7)), running);
    write_atomic(root, running);
    let mut retired = Vec::new();
    while retired.len() < 2 {
        retired.push(
            rx.recv_timeout(RECV)
                .expect("expected the retirement and the tab status"),
        );
    }
    retired.sort_by_key(|event| event.tab_id);
    assert_eq!(retired[0].tab_id, None);
    assert_eq!(retired[0].status.state, AgentState::Unknown);
    assert_eq!(retired[1].tab_id, Some(7));
    assert_eq!(retired[1].status.state, AgentState::Running);

    let idle = r#"{"state":"idle","agent":"codex","tabId":7}"#;
    write_atomic_file(&status_path(root, Some(7)), idle);
    write_atomic(root, idle);
    let event = expect_state(&rx, AgentState::Idle);
    assert_eq!(event.tab_id, Some(7));
    assert!(
        rx.recv_timeout(QUIET).is_err(),
        "the retired legacy status must stay unknown"
    );
}

#[test]
fn sibling_tab_updates_are_independent_and_ignore_the_shared_mirror() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = status_path(root, Some(7));
    let second = status_path(root, Some(8));
    let first_running = r#"{"state":"running","agent":"codex","tabId":7}"#;
    let first_idle = r#"{"state":"idle","agent":"codex","tabId":7}"#;
    let second_running = r#"{"state":"running","agent":"codex","tabId":8}"#;
    write_atomic_file(&first, first_running);
    write_atomic(root, first_running);

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    assert_eq!(expect_state(&rx, AgentState::Running).tab_id, Some(7));
    write_atomic_file(&second, second_running);
    write_atomic(root, second_running);
    assert_eq!(expect_state(&rx, AgentState::Running).tab_id, Some(8));
    write_atomic_file(&first, first_idle);
    write_atomic(root, first_idle);
    assert_eq!(expect_state(&rx, AgentState::Idle).tab_id, Some(7));
    assert!(rx.recv_timeout(QUIET).is_err());
}

#[test]
fn existing_file_reported_on_watch() {
    let dir = tempfile::tempdir().unwrap();
    write_atomic(dir.path(), &status_json("running"));

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();

    let event = expect_state(&rx, AgentState::Running);
    assert_eq!(event.status.session_file.as_deref(), Some("/tmp/s.jsonl"));
    assert_eq!(
        event.status.timestamp.as_deref(),
        Some("2026-07-19T12:00:00.000Z")
    );
}

#[test]
fn atomic_rename_writes_deliver_updates() {
    let dir = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    expect_state(&rx, AgentState::Unknown); // initial

    write_atomic(dir.path(), &status_json("running"));
    expect_state(&rx, AgentState::Running);

    write_atomic(dir.path(), &status_json("waiting"));
    expect_state(&rx, AgentState::Waiting);

    write_atomic(dir.path(), &status_json("idle"));
    expect_state(&rx, AgentState::Idle);
}

#[test]
fn malformed_json_is_skipped_and_last_good_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    expect_state(&rx, AgentState::Unknown);

    write_atomic(dir.path(), &status_json("running"));
    expect_state(&rx, AgentState::Running);

    // Truncated / garbage writes must not produce events.
    write_atomic(dir.path(), r#"{"state": "run"#);
    assert!(
        rx.recv_timeout(QUIET).is_err(),
        "malformed JSON must not produce an event"
    );

    // Recovery: the next valid write comes through.
    write_atomic(dir.path(), &status_json("idle"));
    expect_state(&rx, AgentState::Idle);
}

#[test]
fn unknown_state_string_maps_to_unknown_variant() {
    let dir = tempfile::tempdir().unwrap();
    // Forward compatibility: a future state name parses as Unknown rather than
    // being dropped as malformed.
    write_atomic(dir.path(), &status_json("compacting"));

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    let event = expect_state(&rx, AgentState::Unknown);
    assert_eq!(event.status.session_file.as_deref(), Some("/tmp/s.jsonl"));
}

#[test]
fn null_session_file_parses() {
    let dir = tempfile::tempdir().unwrap();
    write_atomic(
        dir.path(),
        r#"{"state": "idle", "timestamp": "2026-07-19T12:00:00Z", "sessionFile": null}"#,
    );
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    let event = expect_state(&rx, AgentState::Idle);
    assert_eq!(event.status.session_file, None);
}

#[test]
fn multiple_roots_are_keyed_correctly() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(a.path()).unwrap();
    watcher.watch(b.path()).unwrap();
    expect_state(&rx, AgentState::Unknown);
    expect_state(&rx, AgentState::Unknown);

    write_atomic(a.path(), &status_json("running"));
    let event = expect_state(&rx, AgentState::Running);
    assert_eq!(event.worktree_root, a.path());

    write_atomic(b.path(), &status_json("waiting"));
    let event = expect_state(&rx, AgentState::Waiting);
    assert_eq!(event.worktree_root, b.path());
}

// Windows symlinks need admin or Developer Mode, so the link is Unix-only.
#[cfg(unix)]
#[test]
fn events_arrive_when_the_root_is_reached_through_a_symlink() {
    // Regression: the macOS FSEvents backend reports *canonicalized* paths, so
    // routing an event by `starts_with(<caller-supplied dir>)` silently matched
    // nothing whenever any path component was a symlink — and `/var` -> is
    // exactly that on macOS, which is where tempdirs live. Linux/inotify does
    // not canonicalize, so CI never saw it. Watch through a deliberate symlink
    // so the bug reproduces on every platform, not just macOS.
    let real = tempfile::tempdir().unwrap();
    let link_parent = tempfile::tempdir().unwrap();
    let link = link_parent.path().join("worktree-link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(&link).unwrap();
    expect_state(&rx, AgentState::Unknown);

    // Write through the *real* path; the watch was registered on the symlink.
    write_atomic(real.path(), &status_json("running"));
    let event = expect_state(&rx, AgentState::Running);
    // Events are reported under the path the caller registered, not the
    // resolved one — the registry key is an implementation detail.
    assert_eq!(event.worktree_root, link);

    // ...and unwatch must resolve identically, or it would leak the watch.
    watcher.unwatch(&link).unwrap();
    assert!(watcher.watched().is_empty());
}

#[test]
fn unwatch_stops_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    expect_state(&rx, AgentState::Unknown);

    watcher.unwatch(dir.path()).unwrap();
    write_atomic(dir.path(), &status_json("running"));
    assert!(rx.recv_timeout(QUIET).is_err(), "no events after unwatch");
    assert!(watcher.watched().is_empty());
}

#[test]
fn duplicate_content_is_not_redelivered() {
    let dir = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(dir.path()).unwrap();
    expect_state(&rx, AgentState::Unknown);

    let payload = status_json("running");
    write_atomic(dir.path(), &payload);
    expect_state(&rx, AgentState::Running);

    // Identical content (same timestamp): the OS reports events, the watcher
    // dedupes them.
    write_atomic(dir.path(), &payload);
    assert!(
        rx.recv_timeout(QUIET).is_err(),
        "identical content must not be redelivered"
    );
}

#[test]
fn the_agent_field_identifies_the_writer_and_is_optional() {
    // Every agent shares one status.json per worktree; the agent field is
    // what stops claude's work being announced as pi (the registered kind).
    let with: status_watch::AgentStatus = serde_json::from_str(
        r#"{"state":"idle","agent":"claude-code","timestamp":"t","sessionFile":null}"#,
    )
    .unwrap();
    assert_eq!(with.agent.as_deref(), Some("claude-code"));

    let without: status_watch::AgentStatus =
        serde_json::from_str(r#"{"state":"idle","timestamp":"t","sessionFile":null}"#).unwrap();
    assert!(without.agent.is_none(), "old files must keep parsing");
}

#[test]
fn watching_a_missing_root_does_not_create_it() {
    // A worktree removed while its row is still listed must stay gone: watching
    // it used to `create_dir_all(<root>/.harness)`, rebuilding an empty folder
    // that then blocked deleting the task ("is not a working tree").
    let parent = tempfile::tempdir().unwrap();
    let gone = parent.path().join("removed-worktree");
    let (mut watcher, _rx) = StatusWatcher::new().unwrap();
    assert!(watcher.watch(&gone).is_err());
    assert!(!gone.exists(), "watch must not recreate a missing root");
    assert!(watcher.watched().is_empty());
}

/// `git` in `dir` with no user or system config.
fn git(dir: &Path, args: &[&str]) {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let ok = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

#[test]
fn status_files_git_tracks_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write_atomic(root, &status_json("waiting"));
    git(root, &["add", "-f", ".harness/status.json"]);
    git(root, &["commit", "-q", "-m", "init"]);
    // Not tracked: read as usual.
    write_atomic_file(&status_path(root, Some(3)), &status_json("running"));

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.tab_id, None);
    assert_eq!(legacy.status.session_file, None);
    let tab = expect_state(&rx, AgentState::Running);
    assert_eq!(tab.tab_id, Some(3));
}

/// Runs `read` on its own thread; `None` if it hasn't returned within a
/// few seconds. Then opens `fifo` for writing from a detached thread, so a
/// reader still waiting on it gets end-of-file and the thread ends.
#[cfg(unix)]
fn within_seconds<T: Send + 'static>(
    fifo: &Path,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    let got = rx.recv_timeout(Duration::from_secs(5)).ok();
    let fifo = fifo.to_path_buf();
    std::thread::spawn(move || {
        let _ = fs::OpenOptions::new().write(true).open(fifo);
    });
    got
}

#[cfg(unix)]
#[test]
fn a_status_path_that_is_not_a_regular_file_reads_as_missing_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::create_dir_all(root.join(".harness")).unwrap();
    let fifo = status_path(&root, None);
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    std::os::unix::fs::symlink("/dev/null", status_path(&root, Some(2))).unwrap();

    let watched = root.clone();
    let got = within_seconds(&fifo, move || {
        let (mut watcher, rx) = StatusWatcher::new().unwrap();
        watcher.watch(&watched).unwrap();
        let first = rx.recv_timeout(RECV).ok();
        let more = rx.recv_timeout(QUIET).ok();
        (first.map(|e| (e.tab_id, e.status.state)), more)
    });
    let (first, more) = got.expect("watch must return at once");
    assert_eq!(first, Some((None, AgentState::Unknown)));
    assert_eq!(more, None, "nothing is read from the device");
}

#[test]
fn an_oversized_status_file_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let padding = " ".repeat(300 * 1024);
    write_atomic(root, &format!(r#"{{"state":"waiting"{padding}}}"#));
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    expect_state(&rx, AgentState::Unknown);
}

#[test]
fn reading_one_status_file_follows_the_watchers_rules() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write_atomic_file(&status_path(root, Some(1)), &status_json("waiting"));
    git(root, &["add", "-f", ".harness/status-tab-1.json"]);
    git(root, &["commit", "-q", "-m", "init"]);
    write_atomic_file(&status_path(root, Some(2)), &status_json("running"));
    write_atomic_file(&status_path(root, Some(3)), &" ".repeat(300 * 1024));

    assert_eq!(read_status_file(root, Some(1)), None, "tracked");
    assert_eq!(
        read_status_file(root, Some(2)).as_deref(),
        Some(status_json("running").as_bytes())
    );
    assert_eq!(read_status_file(root, Some(3)), None, "oversized");
    assert_eq!(read_status_file(root, Some(4)), None, "missing");
}

#[cfg(unix)]
#[test]
fn reading_one_status_file_returns_promptly_for_a_pipe() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::create_dir_all(root.join(".harness")).unwrap();
    let fifo = status_path(&root, Some(5));
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let got = within_seconds(&fifo, move || read_status_file(&root, Some(5)));
    assert_eq!(got, Some(None));
}
