//! PrWatcher behavior with a scripted gh.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge::{CommandOutput, CommandRunner, ForgeError, GhCli, PrWatcher, WatchTarget};

const PR_WATCH: &str = include_str!("../fixtures/pr_watch.json");
const PR_REVIEW_COMMENTS: &str = include_str!("../fixtures/pr_review_comments.json");
const URL: &str = "https://github.com/o/r/pull/42";
const VIEW: &str = "pr view --json number,url,headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup,reviews -- https://github.com/o/r/pull/42";
const COMMENTS: &str = "api --paginate repos/o/r/pulls/42/comments?per_page=100";
const LOGIN: &str = "api user --jq .login";

const RECV: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(60);

#[derive(Clone)]
struct Gh {
    calls: Arc<Mutex<Vec<String>>>,
    view: Arc<Mutex<(i32, String, String)>>,
    login_ok: Arc<AtomicBool>,
    /// The thread that ran `gh --version`.
    probed_on: Arc<Mutex<Option<String>>>,
}

impl Gh {
    fn new() -> Self {
        Gh {
            calls: Arc::default(),
            view: Arc::new(Mutex::new((0, PR_WATCH.into(), String::new()))),
            login_ok: Arc::new(AtomicBool::new(true)),
            probed_on: Arc::default(),
        }
    }
    fn count(&self, args: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|c| *c == args).count()
    }
}

impl CommandRunner for Gh {
    fn run(&self, _cwd: Option<&Path>, _program: &str, args: &[&str]) -> io::Result<CommandOutput> {
        let key = args.join(" ");
        let out = |code: i32, stdout: &str, stderr: &str| {
            Ok(CommandOutput {
                status: Some(code),
                stdout: stdout.into(),
                stderr: stderr.into(),
            })
        };
        if key == "--version" {
            *self.probed_on.lock().unwrap() = std::thread::current().name().map(str::to_string);
            return out(0, "gh version 2.62.0\n", "");
        }
        self.calls.lock().unwrap().push(key.clone());
        match key.as_str() {
            LOGIN if self.login_ok.load(Ordering::SeqCst) => out(0, "me\n", ""),
            LOGIN => out(1, "", "not logged in"),
            VIEW => {
                let (code, stdout, stderr) = self.view.lock().unwrap().clone();
                out(code, &stdout, &stderr)
            }
            COMMENTS => out(0, PR_REVIEW_COMMENTS, ""),
            other => panic!("unexpected command: gh {other}"),
        }
    }
}

fn target() -> WatchTarget {
    WatchTarget {
        key: "t/w1".into(),
        repo_dir: PathBuf::from("/repos/demo"),
        pr_url: URL.into(),
    }
}

#[test]
fn new_target_reports_at_once() {
    let gh = Gh::new();
    let (w, rx) = PrWatcher::spawn(GhCli::with_runner(gh), Duration::from_secs(3600));
    w.set_targets(vec![target()]);
    let report = rx.recv_timeout(RECV).unwrap();
    assert_eq!(report.key, "t/w1");
    assert_eq!(report.pr_url, URL);
    assert_eq!(report.me, "me");
    let (pr, comments) = report.result.unwrap().unwrap();
    assert_eq!(pr.number, 42);
    assert_eq!(comments.len(), 2);
    w.stop();
}

#[test]
fn spawn_with_probes_gh_on_the_watcher_thread() {
    let gh = Gh::new();
    let runner = gh.clone();
    let (w, rx) = PrWatcher::spawn_with(
        move || GhCli::with_runner(runner),
        Duration::from_secs(3600),
    );
    w.set_targets(vec![target()]);
    rx.recv_timeout(RECV).unwrap();
    assert_eq!(gh.probed_on.lock().unwrap().as_deref(), Some("pr-watcher"));
    w.stop();
}

#[test]
fn no_reports_until_login_known() {
    let gh = Gh::new();
    gh.login_ok.store(false, Ordering::SeqCst);
    let (w, rx) = PrWatcher::spawn(GhCli::with_runner(gh.clone()), INTERVAL);
    w.set_targets(vec![target()]);
    assert!(rx.recv_timeout(QUIET).is_err());
    assert_eq!(gh.count(VIEW), 0);
    gh.login_ok.store(true, Ordering::SeqCst);
    let report = rx.recv_timeout(RECV).unwrap();
    assert_eq!(report.me, "me");
    w.stop();
}

#[test]
fn missing_pr_reports_none_without_fetching_comments() {
    let gh = Gh::new();
    *gh.view.lock().unwrap() = (
        1,
        String::new(),
        "GraphQL: Could not resolve to a PullRequest with the number of 42.".into(),
    );
    let (w, rx) = PrWatcher::spawn(GhCli::with_runner(gh.clone()), Duration::from_secs(3600));
    w.set_targets(vec![target()]);
    assert_eq!(rx.recv_timeout(RECV).unwrap().result, Ok(None));
    assert_eq!(gh.count(COMMENTS), 0);
    w.stop();
}

#[test]
fn two_calls_per_pr_per_cycle() {
    let gh = Gh::new();
    let (w, rx) = PrWatcher::spawn(GhCli::with_runner(gh.clone()), Duration::from_secs(3600));
    w.set_targets(vec![target()]);
    rx.recv_timeout(RECV).unwrap();
    // The same list again changes nothing: no second look this cycle.
    w.set_targets(vec![target()]);
    assert!(rx.recv_timeout(QUIET).is_err());
    w.stop();
    let calls = gh.calls.lock().unwrap().clone();
    let per_pr: Vec<_> = calls.iter().filter(|c| *c != LOGIN).collect();
    assert_eq!(per_pr, [VIEW, COMMENTS]);
    assert_eq!(gh.count(LOGIN), 1);
}

#[test]
fn error_reaches_the_report() {
    let gh = Gh::new();
    *gh.view.lock().unwrap() = (1, String::new(), "HTTP 502 bad gateway".into());
    let (w, rx) = PrWatcher::spawn(GhCli::with_runner(gh.clone()), Duration::from_secs(3600));
    w.set_targets(vec![target()]);
    let report = rx.recv_timeout(RECV).unwrap();
    assert!(matches!(report.result, Err(ForgeError::CommandFailed { .. })));
    assert_eq!(gh.count(COMMENTS), 0);
    w.stop();
}
