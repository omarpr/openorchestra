//! Background watcher for the PRs of task members: per PR, every interval,
//! one `gh pr view` and (when the PR exists) one `gh api …/comments`.
//! The signed-in login is read once and kept; while it is unknown nothing
//! is reported, since the app cannot tell the user's own comments apart.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::{repo_of_pr_url, CommandRunner, ForgeError, GhCli, PrWatch, ReviewComment};

/// One PR to watch. `key` is the caller's name for it and comes back on
/// the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTarget {
    pub key: String,
    pub repo_dir: PathBuf,
    pub pr_url: String,
}

/// What one look at a PR found. `Ok(None)` means the PR is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchReport {
    pub key: String,
    pub pr_url: String,
    /// The signed-in user's login.
    pub me: String,
    pub result: Result<Option<(PrWatch, Vec<ReviewComment>)>, ForgeError>,
}

/// The watcher thread's handle.
pub struct PrWatcher {
    stop: Arc<AtomicBool>,
    targets: Arc<Mutex<Vec<WatchTarget>>>,
    handle: Option<JoinHandle<()>>,
}

impl PrWatcher {
    /// Spawn the loop. A target is looked at at once, then every `interval`.
    pub fn spawn<R: CommandRunner + Send + Sync + 'static>(
        gh: GhCli<R>,
        interval: Duration,
    ) -> (PrWatcher, Receiver<WatchReport>) {
        Self::spawn_with(move || gh, interval)
    }

    /// [`PrWatcher::spawn`], building the `GhCli` on the watcher's own
    /// thread: `GhCli::new` runs `gh --version`, which must not block the
    /// caller (the UI thread at startup).
    pub fn spawn_with<R: CommandRunner + Send + Sync + 'static>(
        make_gh: impl FnOnce() -> GhCli<R> + Send + 'static,
        interval: Duration,
    ) -> (PrWatcher, Receiver<WatchReport>) {
        let (tx, rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let targets = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = Arc::clone(&stop);
        let thread_targets = Arc::clone(&targets);
        let handle = std::thread::Builder::new()
            .name("pr-watcher".into())
            .spawn(move || watch_loop(make_gh(), interval, thread_targets, thread_stop, tx))
            .expect("failed to spawn pr-watcher thread");
        (
            PrWatcher {
                stop,
                targets,
                handle: Some(handle),
            },
            rx,
        )
    }

    /// Follow exactly these PRs. One already followed keeps its schedule.
    pub fn set_targets(&self, targets: Vec<WatchTarget>) {
        *self.targets.lock().unwrap() = targets;
    }

    /// Signal the thread to stop and wait for it.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PrWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn watch_loop<R: CommandRunner + Send + Sync + 'static>(
    gh: GhCli<R>,
    interval: Duration,
    targets: Arc<Mutex<Vec<WatchTarget>>>,
    stop: Arc<AtomicBool>,
    tx: Sender<WatchReport>,
) {
    let tick = interval
        .min(Duration::from_millis(200))
        .max(Duration::from_millis(1));
    let mut due: HashMap<String, Instant> = HashMap::new();
    let mut login: Option<String> = None;

    while !stop.load(Ordering::Relaxed) {
        let current: Vec<WatchTarget> = targets.lock().unwrap().clone();
        due.retain(|k, _| current.iter().any(|t| &t.key == k));
        for target in current {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let now = Instant::now();
            if due.get(&target.key).is_some_and(|at| *at > now) {
                continue;
            }
            due.insert(target.key.clone(), now + interval);
            if login.is_none() {
                login = gh.viewer_login(&target.repo_dir).ok();
            }
            let Some(me) = login.clone() else {
                continue; // retried on this target's next cycle
            };
            let result = look(&gh, &target);
            let report = WatchReport {
                key: target.key,
                pr_url: target.pr_url,
                me,
                result,
            };
            if tx.send(report).is_err() {
                return; // receiver gone
            }
        }
        std::thread::sleep(tick);
    }
}

/// `gh pr view`, then (only when the PR exists) its line comments.
fn look<R: CommandRunner>(
    gh: &GhCli<R>,
    target: &WatchTarget,
) -> Result<Option<(PrWatch, Vec<ReviewComment>)>, ForgeError> {
    let Some(watch) = gh.pr_watch(&target.repo_dir, &target.pr_url)? else {
        return Ok(None);
    };
    let repo = repo_of_pr_url(&target.pr_url).ok_or_else(|| ForgeError::Parse {
        message: format!("not a pull request URL: {}", target.pr_url),
    })?;
    let comments = gh.pr_review_comments(&target.repo_dir, &repo, watch.number)?;
    Ok(Some((watch, comments)))
}
