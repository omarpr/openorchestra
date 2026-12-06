//! Reading the Factory board off the UI thread, and the caches that keep
//! the values drawn from it from being worked out again every frame. Pure
//! but for [`read_board`], which runs on a background thread, and
//! [`lease_gate`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use ::factory::{Blueprint, Layout, Rerun, Run, RunState};

use super::factory::{SkillAsk, ask_reusable, held_for_skill, run_skill_review, skill_ask};
use super::factory_board::{
    ArchivedCache, BoardEntry, EntryWorkflow, FactorySummary, SnapshotCache, brief_files, factory_summary, load_board,
};

/// What [`LoadGate::request`] says to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadStart {
    /// Start load number `.0`.
    Start(u64),
    /// A load is in flight: another starts once it is done.
    Queued,
}

/// What [`LoadGate::finished`] says to do with a load that came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadDone {
    /// Put it on screen, then start load `rerun` if one was asked for
    /// while it was in flight.
    Apply { rerun: Option<u64> },
    /// Not the load in flight (an older one): drop its entries.
    Discard,
}

/// One board load at a time: a reload asked for while one is in flight
/// starts once it is done (any number of them, one load), so loads never
/// pile up and an older one never lands over a newer one.
#[derive(Debug, Default)]
pub(crate) struct LoadGate {
    /// The number of the last load started.
    last: u64,
    in_flight: Option<u64>,
    again: bool,
    /// Archived tasks whose cached entries were dropped while the caches
    /// were out with the load in flight: dropped again when they come back.
    dropped: Vec<String>,
}

impl LoadGate {
    pub(crate) fn request(&mut self) -> LoadStart {
        if self.in_flight.is_some() {
            self.again = true;
            return LoadStart::Queued;
        }
        LoadStart::Start(self.start())
    }

    fn start(&mut self) -> u64 {
        self.last += 1;
        self.in_flight = Some(self.last);
        self.last
    }

    /// A load is in flight.
    pub(crate) fn loading(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Drop archived task `slug`'s cached entries from `archived` (the
    /// workspace's), and, while a load has the caches, from the ones it
    /// brings back.
    pub(crate) fn drop_archived(&mut self, archived: &mut ArchivedCache, slug: &str) {
        archived.remove(slug);
        if self.loading() {
            self.dropped.push(slug.to_string());
        }
    }

    /// Load `generation` came back with `archived`, its cache of archived
    /// tasks' entries, which loses the ones dropped while it was out.
    pub(crate) fn finished(&mut self, generation: u64, archived: &mut ArchivedCache) -> LoadDone {
        if self.in_flight != Some(generation) {
            return LoadDone::Discard;
        }
        for slug in self.dropped.drain(..) {
            archived.remove(&slug);
        }
        self.in_flight = None;
        let rerun = std::mem::take(&mut self.again).then(|| self.start());
        LoadDone::Apply { rerun }
    }
}

/// Serializes probing a run's lease with taking one: a probe holds the lock
/// for a moment, so one on a background thread could otherwise make this
/// instance's own lease of that run fail as if another instance held it.
pub(crate) fn lease_gate() -> MutexGuard<'static, ()> {
    static GATE: Mutex<()> = Mutex::new(());
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a background board load needs, owned.
pub(crate) struct BoardRequest {
    pub tasks_root: PathBuf,
    pub tasks: Vec<worktrees::Task>,
    pub snapshots: SnapshotCache,
    pub archived: ArchivedCache,
    /// While the view is open, the leases are probed, but for these runs,
    /// which this instance has loaded (its own lease reads as taken).
    pub probe: Option<HashSet<String>>,
    /// The worktree each run this instance has loaded works in; any other
    /// run's is its task's member's.
    pub run_cwds: HashMap<String, PathBuf>,
    /// What to work out each run's verification skill ask from; `None`
    /// works out none.
    pub skills: Option<SkillRequest>,
}

/// What a board load needs to work out the verification skill each run
/// asks the owner to approve ([`skill_asks`]).
pub(crate) struct SkillRequest {
    /// Where openOrchestra keeps the repos' skills and approvals.
    pub store: PathBuf,
    /// Each repo's main worktree, by repo (project) name: its key
    /// ([`::factory::repo_key`]) is what skills are approved under.
    pub repo_roots: HashMap<String, PathBuf>,
    /// The asks the last read found, by run id: one for the same skill as
    /// it is now is kept, not compared and read again.
    pub known: HashMap<String, SkillAsk>,
}

/// A background board load's result, with the caches it took.
pub(crate) struct BoardRead {
    pub entries: Vec<BoardEntry>,
    /// The runs whose lease another instance holds; `None` when not probed.
    pub locked_elsewhere: Option<HashSet<String>>,
    pub snapshots: SnapshotCache,
    pub archived: ArchivedCache,
    /// The verification skill each run asks the owner to approve, by run
    /// id; `None` when not asked to work them out.
    pub skill_asks: Option<HashMap<String, SkillAsk>>,
}

/// The board, read from disk, with the files each waiting run's review
/// brief offers to open, and, when asked, which of its runs another
/// instance holds. Only a task's newest unfinished run offers an action
/// (none of an archived task's does), so only those are probed.
pub(crate) fn read_board(req: BoardRequest) -> BoardRead {
    let BoardRequest {
        tasks_root,
        tasks,
        mut snapshots,
        mut archived,
        probe,
        run_cwds,
        skills,
    } = req;
    let mut entries = load_board(&tasks_root, &tasks, &mut snapshots, &mut archived);
    // An archived task's run is never reviewed: it offers no action.
    for e in entries.iter_mut().filter(|e| !e.archived) {
        if let Some(worktree) = run_worktree(e, &tasks, &run_cwds) {
            e.brief_files = brief_files(&e.run, &worktree);
        }
    }
    let locked_elsewhere = probe.map(|loaded| {
        entries
            .iter()
            .filter(|e| {
                e.newest
                    && !e.archived
                    && !matches!(e.run.state, RunState::Completed)
                    && !loaded.contains(&e.run.id)
            })
            .filter(|e| {
                let runs_dir = ::factory::runs_dir(&tasks_root, &e.task_slug);
                let _gate = lease_gate();
                ::factory::run_locked_elsewhere(&runs_dir, &e.run.id).unwrap_or_else(|err| {
                    log::warn!("could not probe the lease on factory run {}: {err}", e.run.id);
                    false
                })
            })
            .map(|e| e.run.id.clone())
            .collect()
    });
    let skill_asks = skills.map(|req| skill_asks(&entries, &tasks, &run_cwds, req));
    BoardRead {
        entries,
        locked_elsewhere,
        snapshots,
        archived,
        skill_asks,
    }
}

/// The worktree board run `e` works in: `run_cwds`' (the runs this
/// instance has loaded), else its task's member's.
fn run_worktree(e: &BoardEntry, tasks: &[worktrees::Task], run_cwds: &HashMap<String, PathBuf>) -> Option<PathBuf> {
    run_cwds.get(&e.run.id).cloned().or_else(|| {
        let task = tasks.iter().find(|t| t.id == e.task_id)?;
        Some(task.members.first()?.path.clone())
    })
}

/// The verification skill each of `entries`' runs asks the owner to
/// approve ([`run_skill_review`]): a task's newest run, not archived, on a
/// workflow of its own that verifies (or held for its skill, whatever its
/// workflow), in its worktree (`run_cwds`', else
/// its task's member's). An ask `req` already knows for the same skill as
/// it is now is kept as it is.
fn skill_asks(
    entries: &[BoardEntry],
    tasks: &[worktrees::Task],
    run_cwds: &HashMap<String, PathBuf>,
    req: SkillRequest,
) -> HashMap<String, SkillAsk> {
    let SkillRequest { store, repo_roots, mut known } = req;
    let mut keys: HashMap<String, String> = HashMap::new();
    let mut out = HashMap::new();
    for e in entries.iter().filter(|e| e.newest && !e.archived) {
        // A run held for its skill needs no workflow to show it: the hold
        // names it.
        let bp = match &e.workflow {
            EntryWorkflow::Own(bp) => Some(bp.as_ref()),
            _ if held_for_skill(&e.run) => None,
            _ => continue,
        };
        let Some(root) = repo_roots.get(&e.repo) else {
            continue;
        };
        let key = keys
            .entry(e.repo.clone())
            .or_insert_with(|| ::factory::repo_key(root))
            .clone();
        let key = key.as_str();
        let Some(worktree) = run_worktree(e, tasks, run_cwds) else {
            continue;
        };
        let review = match bp {
            Some(bp) => run_skill_review(bp, &e.run, &worktree, &store, key),
            None => Ok(e.run.skill_review.clone()),
        };
        let review = match review {
            Ok(Some(review)) => review,
            Ok(None) => continue,
            Err(err) => {
                log::warn!("could not check the verification skill of factory run {} ({err})", e.run.id);
                continue;
            }
        };
        // An approval made since the last read, here or elsewhere, changes
        // what the diff is against.
        let base = ::factory::approved_fingerprint(&store, key, &review.source).unwrap_or_else(|err| {
            log::warn!("could not read the skill approvals of {key} ({err})");
            None
        });
        let ask = match known.remove(&e.run.id) {
            Some(ask) if ask_reusable(&ask, &review, key, &worktree, base.as_deref()) => ask,
            _ => skill_ask(&store, key, &worktree, review, base),
        };
        out.insert(e.run.id.clone(), ask);
    }
    out
}

/// A few values worked out from a key, kept so they are worked out again
/// only when the key changes: at most `cap` of them, the last used first.
#[derive(Debug)]
pub(crate) struct Memo<K, V> {
    cap: usize,
    slots: Vec<(K, V)>,
}

impl<K, V: Clone> Memo<K, V> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            slots: Vec::new(),
        }
    }

    /// The value kept for the key `hit` matches, else `compute`'s, kept
    /// under `key()`.
    pub(crate) fn get_or_insert(
        &mut self,
        hit: impl Fn(&K) -> bool,
        key: impl FnOnce() -> K,
        compute: impl FnOnce() -> V,
    ) -> V {
        if let Some(i) = self.slots.iter().position(|(k, _)| hit(k)) {
            let slot = self.slots.remove(i);
            self.slots.insert(0, slot);
            return self.slots[0].1.clone();
        }
        let value = compute();
        self.slots.truncate(self.cap - 1);
        self.slots.insert(0, (key(), value.clone()));
        value
    }
}

/// What a run's graph layout is worked out from: the run, its workflow,
/// the stages its attempts went through and the reruns drawn on it.
#[derive(Debug)]
pub(crate) struct GraphKey {
    run_id: String,
    blueprint: Blueprint,
    stages: Vec<String>,
    reruns: Vec<(String, Rerun)>,
}

impl GraphKey {
    fn new(bp: &Blueprint, run: &Run, reruns: &[(String, Rerun)]) -> Self {
        Self {
            run_id: run.id.clone(),
            blueprint: bp.clone(),
            stages: run.attempts.iter().map(|a| a.stage.clone()).collect(),
            reruns: reruns.to_vec(),
        }
    }

    fn is_for(&self, bp: &Blueprint, run: &Run, reruns: &[(String, Rerun)]) -> bool {
        self.run_id == run.id
            && self.reruns == reruns
            && self.stages.iter().eq(run.attempts.iter().map(|a| &a.stage))
            && self.blueprint == *bp
    }
}

/// Run `run`'s graph layout on `bp`, made by `make` from the run's reruns
/// only when `memo` holds none for the same run, workflow, attempts' stages
/// and reruns.
pub(crate) fn graph_layout(
    memo: &mut Memo<GraphKey, Layout>,
    bp: &Blueprint,
    run: &Run,
    make: impl FnOnce(&[(String, Rerun)]) -> Layout,
) -> Layout {
    let reruns = ::factory::reruns_for(bp, Some(run));
    memo.get_or_insert(
        |k| k.is_for(bp, run, &reruns),
        || GraphKey::new(bp, run, &reruns),
        || make(&reruns),
    )
}

/// The sidebar Factory entry's figures ([`factory_summary`]), kept until
/// the board changes ([`Self::clear`]) or the local day or UTC offset does
/// ("done today").
#[derive(Debug, Default)]
pub(crate) struct SummaryCache {
    kept: Option<(SummaryKey, FactorySummary)>,
}

/// What a kept summary holds for besides the board: the local day and the
/// UTC offset.
type SummaryKey = (Option<chrono::NaiveDate>, i32);

impl SummaryCache {
    /// The board changed.
    pub(crate) fn clear(&mut self) {
        self.kept = None;
    }

    pub(crate) fn get(
        &mut self,
        board: &[BoardEntry],
        now_secs: u64,
        offset_secs: i32,
    ) -> FactorySummary {
        let key = (local_day(now_secs, offset_secs), offset_secs);
        match &self.kept {
            Some((k, value)) if *k == key => value.clone(),
            _ => {
                let value = factory_summary(board, now_secs, offset_secs);
                self.kept = Some((key, value.clone()));
                value
            }
        }
    }
}

/// The local day of `now_secs` at UTC offset `offset_secs`.
fn local_day(now_secs: u64, offset_secs: i32) -> Option<chrono::NaiveDate> {
    let secs = i64::try_from(now_secs).ok()?.checked_add(i64::from(offset_secs))?;
    chrono::DateTime::from_timestamp(secs, 0).map(|d| d.date_naive())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use ::factory::StageResult;

    use super::*;
    use crate::workspace::factory_board::tests::{attempt, done, run, task, write_run};

    fn archived_with(slugs: &[&str]) -> ArchivedCache {
        slugs.iter().map(|s| (s.to_string(), Vec::new())).collect()
    }

    #[test]
    fn a_load_starts_when_none_is_in_flight() {
        let mut gate = LoadGate::default();
        assert!(!gate.loading());
        assert_eq!(gate.request(), LoadStart::Start(1));
        assert!(gate.loading());
        let done = gate.finished(1, &mut ArchivedCache::new());
        assert_eq!(done, LoadDone::Apply { rerun: None });
        assert!(!gate.loading());
        assert_eq!(gate.request(), LoadStart::Start(2));
    }

    #[test]
    fn requests_while_a_load_is_in_flight_coalesce_into_one_more_load() {
        let mut gate = LoadGate::default();
        assert_eq!(gate.request(), LoadStart::Start(1));
        assert_eq!(gate.request(), LoadStart::Queued);
        assert_eq!(gate.request(), LoadStart::Queued);
        assert_eq!(gate.request(), LoadStart::Queued);
        // The load in flight still lands (it is newer than the board on
        // screen), and one more starts for the requests it missed.
        let done = gate.finished(1, &mut ArchivedCache::new());
        assert_eq!(done, LoadDone::Apply { rerun: Some(2) });
        assert!(gate.loading());
        assert_eq!(gate.request(), LoadStart::Queued);
        assert_eq!(
            gate.finished(2, &mut ArchivedCache::new()),
            LoadDone::Apply { rerun: Some(3) }
        );
        assert_eq!(
            gate.finished(3, &mut ArchivedCache::new()),
            LoadDone::Apply { rerun: None }
        );
        assert!(!gate.loading());
    }

    #[test]
    fn a_load_that_is_not_the_one_in_flight_is_discarded() {
        let mut gate = LoadGate::default();
        assert_eq!(gate.request(), LoadStart::Start(1));
        assert_eq!(gate.finished(1, &mut ArchivedCache::new()), LoadDone::Apply { rerun: None });
        assert_eq!(gate.request(), LoadStart::Start(2));
        // Load 1 again (or any older one) never lands over load 2.
        assert_eq!(gate.finished(1, &mut ArchivedCache::new()), LoadDone::Discard);
        assert!(gate.loading());
        assert_eq!(gate.finished(2, &mut ArchivedCache::new()), LoadDone::Apply { rerun: None });
        // Nothing in flight: whatever comes back is discarded.
        assert_eq!(gate.finished(2, &mut ArchivedCache::new()), LoadDone::Discard);
    }

    #[test]
    fn an_archived_task_dropped_while_the_caches_are_out_is_dropped_when_they_return() {
        let mut gate = LoadGate::default();
        // Nothing in flight: dropped from the workspace's cache at once.
        let mut here = archived_with(&["a", "b"]);
        gate.drop_archived(&mut here, "a");
        assert_eq!(here.keys().collect::<Vec<_>>(), ["b"]);
        assert_eq!(gate.request(), LoadStart::Start(1));
        // The load has the caches; the workspace's is empty meanwhile.
        let mut empty = ArchivedCache::new();
        gate.drop_archived(&mut empty, "b");
        let mut back = archived_with(&["b", "c"]);
        assert_eq!(gate.finished(1, &mut back), LoadDone::Apply { rerun: None });
        assert_eq!(back.keys().collect::<Vec<_>>(), ["c"]);
        // Once applied, nothing more is dropped from the next load's.
        assert_eq!(gate.request(), LoadStart::Start(2));
        let mut next = archived_with(&["b"]);
        gate.finished(2, &mut next);
        assert_eq!(next.keys().collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn memo_computes_once_per_key_and_again_when_it_changes() {
        let mut memo: Memo<u32, String> = Memo::new(2);
        let mut computed = 0;
        let mut get = |memo: &mut Memo<u32, String>, k: u32| {
            memo.get_or_insert(
                |kept| *kept == k,
                || k,
                || {
                    computed += 1;
                    format!("v{k}")
                },
            )
        };
        assert_eq!(get(&mut memo, 1), "v1");
        assert_eq!(get(&mut memo, 1), "v1");
        assert_eq!(get(&mut memo, 2), "v2");
        assert_eq!(get(&mut memo, 1), "v1");
        assert_eq!(get(&mut memo, 2), "v2");
        assert_eq!(computed, 2);
    }

    #[test]
    fn memo_keeps_at_most_cap_values_dropping_the_least_recently_used() {
        let mut memo: Memo<u32, u32> = Memo::new(2);
        let mut computed = Vec::new();
        let mut get = |memo: &mut Memo<u32, u32>, k: u32| {
            memo.get_or_insert(|kept| *kept == k, || k, || {
                computed.push(k);
                k
            })
        };
        get(&mut memo, 1);
        get(&mut memo, 2);
        get(&mut memo, 1); // 1 is now the last used
        get(&mut memo, 3); // drops 2
        get(&mut memo, 1);
        get(&mut memo, 2);
        assert_eq!(computed, [1, 2, 3, 2]);
    }

    fn graph_count(memo: &mut Memo<GraphKey, Layout>, bp: &Blueprint, r: &Run) -> Layout {
        graph_layout(memo, bp, r, |reruns| ::factory::layout(bp, reruns))
    }

    #[test]
    fn a_runs_graph_layout_is_made_again_only_when_its_run_workflow_attempts_or_reruns_change() {
        let bp = Blueprint::builtin();
        let mut r = run("r1", "1", RunState::Running { stage: "spec".into() });
        r.attempts.push(attempt("spec", "1", None));
        let mut memo = Memo::new(1);
        let made = std::cell::Cell::new(0);
        let layout_of = |memo: &mut Memo<GraphKey, Layout>, bp: &Blueprint, r: &Run| {
            graph_layout(memo, bp, r, |reruns| {
                made.set(made.get() + 1);
                ::factory::layout(bp, reruns)
            })
        };
        let first = layout_of(&mut memo, &bp, &r);
        assert_eq!(first, ::factory::layout(&bp, &::factory::reruns_for(&bp, Some(&r))));
        assert_eq!(layout_of(&mut memo, &bp, &r), first);
        assert_eq!(made.get(), 1, "same run, workflow and attempts: kept");
        // A new attempt of the same stage (a retry) adds a rerun loop.
        r.attempts.push(attempt("spec", "2", None));
        let retried = layout_of(&mut memo, &bp, &r);
        assert_eq!(made.get(), 2);
        assert_eq!(
            retried,
            ::factory::layout(&bp, &::factory::reruns_for(&bp, Some(&r)))
        );
        // An approval turned on changes the reruns alone.
        let approve = bp
            .stage_order()
            .into_iter()
            .find(|s| !bp.stages[*s].approval)
            .unwrap()
            .to_string();
        r.approvals.insert(approve, true);
        layout_of(&mut memo, &bp, &r);
        assert_eq!(made.get(), 3);
        layout_of(&mut memo, &bp, &r);
        assert_eq!(made.get(), 3);
        // Another workflow.
        let mut other = bp.clone();
        other.name = "other".into();
        layout_of(&mut memo, &other, &r);
        assert_eq!(made.get(), 4);
        // Another run with the same history.
        let mut twin = r.clone();
        twin.id = "r2".into();
        layout_of(&mut memo, &other, &twin);
        assert_eq!(made.get(), 5);
        // And the plain helper agrees with the uncached layout.
        assert_eq!(
            graph_count(&mut Memo::new(1), &bp, &r),
            ::factory::layout(&bp, &::factory::reruns_for(&bp, Some(&r)))
        );
    }

    fn done_today(id: &str, finished: &str) -> BoardEntry {
        let mut r = run(id, "1", RunState::Completed);
        let mut a = attempt("handoff", "1", Some(StageResult::Fail { reason: String::new() }));
        a.finished_at = Some(finished.into());
        r.attempts.push(a);
        BoardEntry {
            run: r,
            task_id: "t".into(),
            task_name: "T".into(),
            task_slug: "t".into(),
            repo: "r".into(),
            newest: true,
            archived: false,
            workflow: super::super::factory_board::EntryWorkflow::Missing,
            kept_prompts: HashSet::new(),
            brief_files: HashMap::new(),
            verify_words: Vec::new(),
        }
    }

    #[test]
    fn the_summary_is_kept_until_the_board_or_the_local_day_changes() {
        const DAY: u64 = 86_400;
        let noon = 20_000 * DAY + DAY / 2;
        let board = vec![done_today("a", &noon.to_string())];
        let mut cache = SummaryCache::default();
        let fresh = |b: &[BoardEntry], now: u64, off: i32| factory_summary(b, now, off);
        assert_eq!(cache.get(&board, noon, 0), fresh(&board, noon, 0));
        assert_eq!(cache.get(&board, noon, 0).line, "1 done today");
        // Kept: a board read but not cleared still gives the kept value.
        assert_eq!(cache.get(&[], noon + 60, 0).line, "1 done today");
        // The next day, "done today" is worked out again.
        assert_eq!(cache.get(&board, noon + DAY, 0), fresh(&board, noon + DAY, 0));
        assert_eq!(cache.get(&board, noon + DAY, 0).line, "");
        // Another UTC offset is another key.
        assert_eq!(cache.get(&board, noon, 3600), fresh(&board, noon, 3600));
        // The board changed.
        cache.clear();
        assert_eq!(cache.get(&[], noon, 0), FactorySummary::default());
    }

    #[test]
    fn a_board_read_finds_the_skill_each_run_asks_to_approve() {
        let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = dir.path().join("store");
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let key = ::factory::repo_key(repo.path());
        let kept = store.join(&key).join("verify").join("SKILL.md");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "# Verify\n").unwrap();
        let entry = |id: &str, archived: bool, own: bool| {
            let mut e = done_today(id, "1");
            e.run.state = RunState::Running { stage: "triage".into() };
            e.archived = archived;
            if own {
                e.workflow = super::super::factory_board::EntryWorkflow::Own(std::sync::Arc::new(Blueprint::builtin()));
            }
            e
        };
        // Under way on a workflow that verifies; archived; with no workflow
        // of its own (from before runs kept one, so no verify stage).
        let entries = vec![entry("a", false, true), entry("b", true, true), entry("c", false, false)];
        let cwds: HashMap<String, PathBuf> =
            ["a", "b", "c"].iter().map(|id| (id.to_string(), wt.clone())).collect();
        let request = |known: HashMap<String, SkillAsk>| SkillRequest {
            store: store.clone(),
            repo_roots: HashMap::from([("r".to_string(), repo.path().to_path_buf())]),
            known,
        };
        let asks = skill_asks(&entries, &[], &cwds, request(HashMap::new()));
        assert_eq!(asks.keys().collect::<Vec<_>>(), vec!["a"]);
        let ask = &asks["a"];
        assert_eq!((ask.review.path.as_path(), ask.text.as_str(), ask.cut), (kept.as_path(), "# Verify\n", false));
        assert_eq!(ask.diff, None, "never approved: the whole skill shows");
        // One known for the same skill is kept, not read again.
        let mut known = ask.clone();
        known.text = "as read before".into();
        let again = skill_asks(&entries, &[], &cwds, request(HashMap::from([("a".to_string(), known.clone())])));
        assert_eq!(again["a"].text, "as read before");
        // Unless an approval was made since it was worked out.
        known.base = Some("approved elsewhere".into());
        let again = skill_asks(&entries, &[], &cwds, request(HashMap::from([("a".to_string(), known)])));
        assert_eq!(again["a"].text, "# Verify\n", "worked out again");
        // Approved: nothing asks.
        assert!(::factory::approve_skill(&store, &key, &ask.review).unwrap());
        assert!(skill_asks(&entries, &[], &cwds, request(HashMap::new())).is_empty());
        // A gotcha added since: what changed shows.
        std::fs::write(&kept, "# Verify\n- wait for the port\n").unwrap();
        let changed = skill_asks(&entries, &[], &cwds, request(HashMap::new()));
        let diff = changed["a"].diff.clone().expect("what changed since the approval");
        assert_eq!(diff.added, vec!["- wait for the port".to_string()]);
    }

    #[test]
    fn a_known_ask_is_kept_only_for_the_same_skill_and_approval() {
        let review = |fp: &str| ::factory::SkillReview {
            source: "kept".into(),
            path: "/s/SKILL.md".into(),
            fingerprint: fp.into(),
        };
        let known = SkillAsk {
            key: "k".into(),
            worktree: "/wt".into(),
            review: review("b"),
            base: Some("a".into()),
            diff: None,
            text: String::new(),
            cut: false,
            files: Vec::new(),
            problem: None,
        };
        let wt = Path::new("/wt");
        assert!(ask_reusable(&known, &review("b"), "k", wt, Some("a")));
        // The skill changed.
        assert!(!ask_reusable(&known, &review("c"), "k", wt, Some("a")));
        // Another approval since: the diff was against the old one.
        assert!(!ask_reusable(&known, &review("b"), "k", wt, Some("a2")));
        assert!(!ask_reusable(&known, &review("b"), "k", wt, None));
        // Another repo, or worktree.
        assert!(!ask_reusable(&known, &review("b"), "k2", wt, Some("a")));
        assert!(!ask_reusable(&known, &review("b"), "k", Path::new("/wt2"), Some("a")));
    }

    fn keep_prompt(root: &Path, slug: &str, run_id: &str, stage: &str, n: u32) {
        let dir = ::factory::runs_dir(root, slug);
        ::factory::keep_prompt(&dir, run_id, stage, n, "the prompt").unwrap();
    }

    #[test]
    fn read_board_marks_kept_prompts_and_probes_only_unloaded_newest_unfinished_runs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let spec = || RunState::Running { stage: "spec".into() };
        // Task a: an old run and its newest, unfinished, held elsewhere.
        write_run(root, "a", &run("a-old", "1", RunState::Completed));
        let mut newest = run("a-new", "2", spec());
        let mut second = attempt("spec", "3", None);
        second.attempt = 2;
        newest.attempts = vec![attempt("spec", "2", None), second];
        write_run(root, "a", &newest);
        keep_prompt(root, "a", "a-new", "spec", 2);
        // Task b: its newest run held too, but loaded here.
        write_run(root, "b", &run("b-new", "1", spec()));
        // Task c: done, its lock still taken; and d: archived.
        write_run(root, "c", &run("c-done", "1", RunState::Completed));
        write_run(root, "d", &run("d-run", "1", spec()));
        let held: Vec<_> = [("a", "a-old"), ("a", "a-new"), ("b", "b-new"), ("c", "c-done"), ("d", "d-run")]
            .iter()
            .map(|(slug, id)| {
                ::factory::lease_run(&::factory::runs_dir(root, slug), id)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        let tasks = vec![
            task("a", 1, false),
            task("b", 1, false),
            task("c", 1, false),
            task("d", 1, true),
        ];
        let request = |probe: Option<HashSet<String>>| BoardRequest {
            tasks_root: root.to_path_buf(),
            tasks: tasks.clone(),
            snapshots: SnapshotCache::new(),
            archived: ArchivedCache::new(),
            probe,
            run_cwds: HashMap::new(),
            skills: None,
        };
        let read = read_board(request(Some(HashSet::from(["b-new".to_string()]))));
        let mut ids: Vec<&str> = read.entries.iter().map(|e| e.run.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["a-new", "a-old", "b-new", "c-done", "d-run"]);
        assert_eq!(read.locked_elsewhere, Some(HashSet::from(["a-new".to_string()])));
        let entry = |id: &str| read.entries.iter().find(|e| e.run.id == id).unwrap();
        assert_eq!(entry("a-new").kept_prompts, HashSet::from([1]));
        assert!(entry("a-old").kept_prompts.is_empty());
        // The archived task's entries came back in its cache.
        assert!(read.archived.contains_key("d"));
        // Not probed while the view is closed.
        assert_eq!(read_board(request(None)).locked_elsewhere, None);
        drop(held);
    }
    #[test]
    fn read_board_finds_the_files_a_waiting_runs_brief_offers_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tasks");
        let (wt, cwd) = (dir.path().join("wt"), dir.path().join("cwd"));
        for d in [&wt, &cwd] {
            std::fs::create_dir_all(d.join("docs")).unwrap();
        }
        std::fs::write(wt.join("docs/x.md"), "spec").unwrap();
        std::fs::write(cwd.join("docs/y.md"), "spec").unwrap();
        let waiting = |id: &str, outputs: &[(&str, &str)]| {
            let mut r = run(id, "1", RunState::AwaitingApproval { stage: "spec".into() });
            r.attempts = vec![attempt("spec", "1", done("implement", outputs))];
            r
        };
        let with_path = |slug: &str, archived: bool| {
            let mut t = task(slug, 1, archived);
            t.members[0].path = wt.clone();
            t
        };
        // In the task's worktree: a file, a blank, and one that is not there.
        write_run(&root, "a", &waiting("a1", &[("spec_path", " docs/x.md "), ("decisions", "docs/none.md")]));
        // Loaded here: looked for in its own cwd.
        write_run(&root, "b", &waiting("b1", &[("spec_path", "docs/y.md")]));
        // Not waiting, or archived: nothing is looked for.
        let mut running = waiting("c1", &[("spec_path", "docs/x.md")]);
        running.state = RunState::Running { stage: "spec".into() };
        write_run(&root, "c", &running);
        write_run(&root, "d", &waiting("d1", &[("spec_path", "docs/x.md")]));
        let read = read_board(BoardRequest {
            tasks_root: root.clone(),
            tasks: vec![with_path("a", false), with_path("b", false), with_path("c", false), with_path("d", true)],
            snapshots: SnapshotCache::new(),
            archived: ArchivedCache::new(),
            probe: None,
            run_cwds: HashMap::from([("b1".to_string(), cwd.clone())]),
            skills: None,
        });
        let files = |id: &str| {
            read.entries.iter().find(|e| e.run.id == id).unwrap().brief_files.clone()
        };
        assert_eq!(files("a1"), HashMap::from([("docs/x.md".to_string(), "docs/x.md".to_string())]));
        assert_eq!(files("b1"), HashMap::from([("docs/y.md".to_string(), "docs/y.md".to_string())]));
        assert!(files("c1").is_empty());
        assert!(files("d1").is_empty());
        // The brief reads them.
        let a1 = read.entries.iter().find(|e| e.run.id == "a1").unwrap();
        let brief = super::super::factory_board::review_brief(&Blueprint::builtin(), &a1.run, &a1.brief_files).unwrap();
        assert_eq!(brief.items[0].path.as_deref(), Some("docs/x.md"));
        assert_eq!(brief.items[1].path, None);
    }
}
