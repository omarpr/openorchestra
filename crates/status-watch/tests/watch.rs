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

/// Whether `root/.harness/<name>` names a file through another spelling
/// (a case-insensitive volume).
fn resolves(root: &Path, name: &str) -> bool {
    root.join(".harness").join(name).exists()
}

#[test]
fn a_tracked_status_file_spelled_in_another_case_is_ignored() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write_atomic_file(
        &root.join(".HARNESS").join("Status.json"),
        &status_json("waiting"),
    );
    write_atomic_file(
        &root.join(".HARNESS").join("STATUS-TAB-4.JSON"),
        &status_json("waiting"),
    );
    git(root, &["add", "-f", "."]);
    git(root, &["commit", "-q", "-m", "init"]);
    // On a case-sensitive volume these are other files: nothing to read.
    assert_eq!(read_status_file(root, None), None);
    assert_eq!(read_status_file(root, Some(4)), None);
    if resolves(root, "status.json") {
        let (mut watcher, rx) = StatusWatcher::new().unwrap();
        watcher.watch(root).unwrap();
        let legacy = expect_state(&rx, AgentState::Unknown);
        assert_eq!(legacy.status.session_file, None);
    }
}

#[test]
fn a_tracked_status_file_spelled_with_folded_letters_is_ignored() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    // U+017F (long s) folds to "s" on case-insensitive volumes.
    let folder = root.join(".harne\u{17f}s");
    write_atomic_file(&folder.join("\u{17f}tatus.json"), &status_json("waiting"));
    git(root, &["add", "-f", "."]);
    git(root, &["commit", "-q", "-m", "init"]);
    if resolves(root, "status.json") {
        assert_eq!(read_status_file(root, None), None, "tracked");
    }
}

#[test]
fn a_status_file_git_starts_tracking_after_watch_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    expect_state(&rx, AgentState::Unknown);

    write_atomic(root, &status_json("running"));
    expect_state(&rx, AgentState::Running);

    // No later write to the file: the change to git's index alone retires
    // the status, as after a checkout that brings a tracked one in.
    git(root, &["add", "-f", ".harness/status.json"]);
    expect_state(&rx, AgentState::Unknown);

    write_atomic(root, &status_json("waiting"));
    let more = rx.recv_timeout(QUIET).ok();
    assert_eq!(more, None, "a tracked file stays unread");
}

#[cfg(unix)]
#[test]
fn a_harness_folder_that_is_a_link_is_not_followed() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write_atomic_file(
        &root.join("real").join("status.json"),
        &status_json("waiting"),
    );
    std::os::unix::fs::symlink("real", root.join(".harness")).unwrap();
    git(root, &["add", "-f", "."]);
    git(root, &["commit", "-q", "-m", "init"]);

    assert_eq!(read_status_file(root, None), None);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    assert!(watcher.watch(root).is_err(), "a linked .harness is refused");
    assert!(
        rx.recv_timeout(QUIET).is_err(),
        "nothing is read through it"
    );
    assert!(watcher.watched().is_empty());
}

#[test]
fn a_checkout_that_brings_in_a_tracked_status_file_ends_unread() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(root, &["checkout", "-q", "-b", "tracked"]);
    write_atomic(root, &status_json("waiting"));
    git(root, &["add", "-f", ".harness/status.json"]);
    git(root, &["commit", "-q", "-m", "track"]);
    git(root, &["checkout", "-q", "main"]);
    assert!(!status_path(root, None).exists());

    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    expect_state(&rx, AgentState::Unknown);
    git(root, &["checkout", "-q", "tracked"]);
    // Git writes the file before its index, so the file may be seen first;
    // once the index is written the status is retired.
    let mut last = None;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(1)) {
        last = Some(event.status.state);
    }
    assert!(matches!(last, None | Some(AgentState::Unknown)), "{last:?}");
}

/// Removes the watch whatever `.harness` became after `watch()`: the entry
/// is found by the root it was watched under, not by resolving `.harness`
/// again.
#[cfg(unix)]
#[test]
fn unwatch_releases_the_watch_after_harness_is_swapped_for_a_link_or_removed() {
    let linked = tempfile::tempdir().unwrap();
    let removed = tempfile::tempdir().unwrap();
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(linked.path()).unwrap();
    watcher.watch(removed.path()).unwrap();
    expect_state(&rx, AgentState::Unknown);
    expect_state(&rx, AgentState::Unknown);

    let harness = linked.path().join(".harness");
    fs::rename(&harness, linked.path().join("real")).unwrap();
    std::os::unix::fs::symlink("real", &harness).unwrap();
    fs::remove_dir(removed.path().join(".harness")).unwrap();

    watcher.unwatch(linked.path()).unwrap();
    watcher.unwatch(removed.path()).unwrap();
    assert!(watcher.watched().is_empty());
    // Released for real: the root can be watched again once its
    // `.harness` is a plain folder.
    fs::remove_file(&harness).unwrap();
    watcher.watch(linked.path()).unwrap();
    assert_eq!(watcher.watched(), [linked.path()]);
}

/// `git` in `dir` that may read a submodule from a local path.
fn git_with_local_submodules(dir: &Path, args: &[&str]) {
    let mut all = vec!["-c", "protocol.file.allow=always"];
    all.extend_from_slice(args);
    git(dir, &all);
}

/// A checkout whose `.harness` is a submodule holding a status file.
fn checkout_with_a_harness_submodule() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    let root = dir.path().join("checkout");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&root).unwrap();
    git(&sub, &["init", "-q"]);
    fs::write(sub.join("status.json"), status_json("waiting")).unwrap();
    git(&sub, &["add", "status.json"]);
    git(&sub, &["commit", "-q", "-m", "status"]);
    git(&root, &["init", "-q"]);
    git_with_local_submodules(
        &root,
        &["submodule", "add", "-q", sub.to_str().unwrap(), ".harness"],
    );
    git(&root, &["commit", "-q", "-m", "submodule"]);
    assert!(status_path(&root, None).is_file());
    (dir, root)
}

#[test]
fn a_harness_folder_committed_as_a_submodule_is_not_read() {
    use status_watch::read_status_file;
    let (_dir, root) = checkout_with_a_harness_submodule();
    assert_eq!(read_status_file(&root, None), None);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(&root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.status.session_file, None);
}

#[test]
fn a_harness_folder_git_records_as_a_submodule_is_not_read_without_its_git_file() {
    use status_watch::read_status_file;
    let (_dir, root) = checkout_with_a_harness_submodule();
    // The submodule's own `.git` gone: the superproject's record of the
    // folder alone sets it aside.
    fs::remove_file(root.join(".harness").join(".git")).unwrap();
    assert_eq!(read_status_file(&root, None), None);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(&root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.status.session_file, None);
}

#[test]
fn a_harness_folder_holding_a_repository_is_not_read() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let harness = root.join(".harness");
    fs::create_dir_all(&harness).unwrap();
    git(&harness, &["init", "-q"]);
    write_atomic(root, &status_json("waiting"));
    assert_eq!(read_status_file(root, None), None);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.status.session_file, None);
}

#[test]
fn status_files_are_not_read_when_git_fails_in_a_checkout() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
    write_atomic(root, &status_json("waiting"));
    // An index git can't read: git can't say what it tracks.
    fs::write(root.join(".git").join("index"), "not an index").unwrap();
    assert_eq!(read_status_file(root, None), None);
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.status.session_file, None);
}

#[test]
fn a_linked_worktree_follows_the_same_rules() {
    use status_watch::read_status_file;
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main");
    let root = dir.path().join("linked");
    fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q"]);
    write_atomic(&main, &status_json("waiting"));
    git(&main, &["add", "-f", ".harness/status.json"]);
    git(&main, &["commit", "-q", "-m", "init"]);
    git(&main, &["worktree", "add", "-q", root.to_str().unwrap()]);
    assert!(root.join(".git").is_file());
    write_atomic_file(&status_path(&root, Some(6)), &status_json("running"));

    assert_eq!(read_status_file(&root, None), None, "tracked");
    assert!(read_status_file(&root, Some(6)).is_some(), "not tracked");
    let (mut watcher, rx) = StatusWatcher::new().unwrap();
    watcher.watch(&root).unwrap();
    let legacy = expect_state(&rx, AgentState::Unknown);
    assert_eq!(legacy.tab_id, None);
    let tab = expect_state(&rx, AgentState::Running);
    assert_eq!(tab.tab_id, Some(6));
    watcher.unwatch(&root).unwrap();

    // A `.git` file git can't follow: git can't say what it tracks.
    fs::write(root.join(".git"), "gitdir: /nonexistent\n").unwrap();
    assert_eq!(read_status_file(&root, Some(6)), None);
}
